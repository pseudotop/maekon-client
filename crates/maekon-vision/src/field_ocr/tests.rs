use super::*;
use async_trait::async_trait;
use maekon_core::{
    error::CoreError,
    error_codes::ProviderCode,
    ports::{
        ocr_provider::{OcrProvider, OcrResult},
        vision::{capture_denied, CaptureGuard},
    },
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

const KEY: FieldKey = FieldKey {
    session: 1,
    process: 2,
    window: 3,
    frame: 4,
    row: 5,
    control: 6,
};
const LIMIT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Guard {
    blocked: AtomicBool,
    deny: Option<CaptureAccess>,
}
impl CaptureGuard for Guard {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        if self.blocked.load(SeqCst)
            || self
                .deny
                .is_some_and(|d| std::mem::discriminant(&d) == std::mem::discriminant(&access))
        {
            return Err(capture_denied("test revocation"));
        }
        Ok(())
    }
}

fn field(kind: Kind) -> Field {
    Field {
        key: KEY,
        kind,
        pixels: GrayImage::new(120, 24),
        glyph_px: 12,
        origin: Origin::Original,
        permit: CapturePermit::new(Arc::new(Guard::default())),
        current: Arc::new(|| Some(KEY)),
    }
}

fn token(text: &str) -> OcrResult {
    OcrResult {
        text: text.to_string(),
        x: 0,
        y: 0,
        width: 20,
        height: 10,
        confidence: 0.0,
    }
}
#[derive(Default)]
struct Probe {
    external: bool,
    endpoint: bool,
    response: Vec<OcrResult>,
    error: bool,
    denied: bool,
    revoke: Option<Arc<Guard>>,
    calls: AtomicUsize,
    delay: Duration,
    expected_size: Option<(u32, u32)>,
}
impl Probe {
    fn new(text: &str) -> Arc<Self> {
        Arc::new(Self {
            response: vec![token(text)],
            ..Self::default()
        })
    }
    fn local(self: &Arc<Self>) -> Engine {
        Engine {
            provider: self.clone(),
            scripts: vec![Script::Latin, Script::Hangul, Script::Digits, Script::Code],
            device: Some(Device::Cpu),
            cold_start: Duration::ZERO,
            runtime: Duration::from_millis(1),
            ready: true,
        }
    }
    fn count(&self) -> usize {
        self.calls.load(SeqCst)
    }
}
#[async_trait]
impl OcrProvider for Probe {
    async fn extract_elements(
        &self,
        image: &[u8],
        format: &str,
    ) -> Result<Vec<OcrResult>, CoreError> {
        self.calls.fetch_add(1, SeqCst);
        assert_eq!(format, "png");
        if let Some(expected) = self.expected_size {
            let pixels = image::load_from_memory(image).unwrap().to_luma8();
            assert_eq!(pixels.dimensions(), expected);
        }
        if let Some(guard) = &self.revoke {
            guard.blocked.store(true, SeqCst);
        }
        if self.denied {
            return Err(capture_denied("test denial"));
        }
        if self.error {
            return Err(CoreError::OcrError {
                code: ProviderCode::OcrFailed,
                message: String::new(),
            });
        }
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        Ok(self.response.clone())
    }
    fn provider_name(&self) -> &str {
        "probe"
    }
    fn is_external(&self) -> bool {
        self.external
    }
    fn egress_endpoint_urls(&self) -> Vec<&str> {
        if self.endpoint {
            vec!["https://example.invalid"]
        } else {
            vec![]
        }
    }
}

fn source(value: &str) -> Source<'_> {
    Source {
        key: KEY,
        value,
        provenance: Provenance::Application,
    }
}

#[tokio::test]
async fn amount_needs_the_same_target_and_independent_source_even_after_two_agree() {
    let engine = Probe::new("USD -1,234.05/kg");
    let other = Probe::new("USD -1,234.05/kg");
    let reader = Reader::default();
    for profile in [engine.local(), other.local()] {
        let value = reader
            .read(field(Kind::Amount), vec![profile], LIMIT)
            .await
            .unwrap();
        assert_eq!(value.sampling, Sampling::Original);
        assert_eq!(value.attempts, 1);
        let valid = source("USD -1,234.05/kg");
        assert_eq!(value.compare(valid), Ok(()));
        for wrong in [
            "USD 1,234.05/kg",
            "USD -1,234.50/kg",
            "EUR -1,234.05/kg",
            "USD -1,234.05/g",
            "USD -1,234.O5/kg",
        ] {
            assert_eq!(value.compare(source(wrong)), Err(Hold::Mismatch));
        }
        for key in [
            FieldKey { session: 2, ..KEY },
            FieldKey { process: 3, ..KEY },
            FieldKey { window: 4, ..KEY },
            FieldKey { frame: 5, ..KEY },
            FieldKey { row: 6, ..KEY },
            FieldKey { control: 7, ..KEY },
        ] {
            assert_eq!(value.compare(Source { key, ..valid }), Err(Hold::Mismatch));
        }
        assert_eq!(
            value.compare(Source {
                provenance: Provenance::Recognition,
                ..valid
            }),
            Err(Hold::Mismatch)
        );
    }
    assert_eq!((engine.count(), other.count()), (1, 1));
}

#[tokio::test]
async fn support_cost_and_privacy_filter_the_inventory_before_inference() {
    let fast = Probe::new("결제 900");
    let slow = Probe::new("no");
    let web = Arc::new(Probe {
        external: true,
        ..Probe::default()
    });
    let url = Arc::new(Probe {
        endpoint: true,
        ..Probe::default()
    });
    let korean = Engine {
        scripts: vec![Script::Hangul],
        ..slow.local()
    };
    let latin = Engine {
        scripts: vec![Script::Latin, Script::Digits],
        ..slow.local()
    };
    let unprobed = Engine {
        device: None,
        ..slow.local()
    };
    let cold = Engine {
        ready: false,
        cold_start: Duration::from_secs(4),
        ..slow.local()
    };
    let ready = Engine {
        device: Some(Device::Accelerator),
        runtime: Duration::from_millis(8),
        ..fast.local()
    };
    let reader = Reader::default();
    let value = reader
        .read(
            field(Kind::Mixed),
            vec![
                web.local(),
                url.local(),
                korean,
                latin,
                unprobed,
                cold,
                ready,
            ],
            LIMIT,
        )
        .await
        .unwrap();
    assert_eq!(value.compare(source("결제 900")), Ok(()));
    assert_eq!(
        (web.count(), url.count(), slow.count(), fast.count()),
        (0, 0, 0, 1)
    );
}

#[tokio::test]
async fn late_or_revoked_work_does_not_retry() {
    let reader = Reader::default();
    let fallback = Probe::new("42");
    let slow = Arc::new(Probe {
        delay: Duration::from_millis(400),
        response: vec![token("42")],
        ..Probe::default()
    });
    let result = reader
        .read(
            field(Kind::Digits),
            vec![slow.local(), fallback.local()],
            Duration::from_millis(100),
        )
        .await;
    assert_eq!(result.err(), Some(Hold::Deadline));
    assert_eq!(slow.count(), 1);
    let guard = Arc::new(Guard::default());
    let denied = Arc::new(Probe {
        revoke: Some(guard.clone()),
        ..Probe::default()
    });
    let input = Field {
        permit: CapturePermit::new(guard),
        ..field(Kind::Digits)
    };
    let result = Reader::default()
        .read(input, vec![denied.local(), fallback.local()], LIMIT)
        .await;
    assert_eq!(result.err(), Some(Hold::Denied));
    assert_eq!((denied.count(), fallback.count()), (1, 0));
}

fn parsed(kind: Kind, words: Vec<OcrResult>) -> Result<String, Hold> {
    verify::Words(words)
        .parse(kind, (120, 24))
        .map(|value| value.to_string())
}

#[test]
fn strict_numeric_forms_keep_leading_zeroes_and_reject_confusables() {
    for (kind, good, bad) in [
        (
            Kind::Amount,
            &[
                "KRW 0",
                "KRW -1,000",
                "USD +1.00",
                "EUR 12.00/h",
                "USD 123,456,789.01/ea",
            ][..],
            &[
                "",
                "KRW ",
                "USD .00",
                "USD -+1.00",
                "KRW 1.01",
                "usd 1.00",
                "EUR 1",
                "USD 1.1",
                "USD 1.123",
                "KRW 1.000",
                "USD 1.0O",
                "USD 1,2.00",
                "KRW ,123",
                "KRW 1234,123",
                "KRW A,123",
                "KRW 2,aaa",
                "KRW 2,345,6",
                "KRW 2,345/",
                "KRW 2,345/kg/h",
                "KRW 2,345/Kg",
                "USD 1.00.",
                "USD 1,000.12/kg ",
                "USD -1,23,456.07",
                "USD 1.00\nEUR 2.00",
                "USD 1.00e5",
                "USD 1.00/ＫＧ",
                "CNY 2.00",
                "1,000원",
            ][..],
        ),
        (
            Kind::Digits,
            &["0", "0000", "123456"],
            &["", " 1", "1 ", "-1", "١", "１", "I", "0O", "1.0", "1 2"],
        ),
        (
            Kind::Identifier,
            &["AB-12", "0", "23-XYZ-77"],
            &[
                "-", "-AB", "12-", "3--4", "O123", "1I", "A1L", "ab", "Z−1", "1.2", "К-8",
            ],
        ),
        (
            Kind::Mixed,
            &["저장 USD 120"],
            &[
                "",
                " ",
                " test",
                "test ",
                "t\r\nt",
                "a\0b",
                "a\u{200d}b",
                "a\u{2066}b",
                "a\u{202e}b",
                "a\u{feff}b",
            ],
        ),
    ] {
        for &s in good {
            assert_eq!(parsed(kind, vec![token(s)]).as_deref(), Ok(s));
        }
        for &s in bad {
            assert_eq!(parsed(kind, vec![token(s)]), Err(Hold::Ambiguous), "{s}");
        }
    }
    for len in [256, 257] {
        let s = "8".repeat(len);
        assert_eq!(parsed(Kind::Digits, vec![token(&s)]).is_ok(), len == 256);
    }
}

#[test]
fn currency_may_be_separated_only_with_a_common_line() {
    let usd = token("USD");
    let amount = OcrResult {
        x: 20,
        y: 5,
        ..token("10.02")
    };
    let pair = |other| parsed(Kind::Amount, vec![usd.clone(), other]);
    assert_eq!(pair(amount.clone()).as_deref(), Ok("USD 10.02"));
    for other in [
        OcrResult {
            x: 19,
            ..amount.clone()
        },
        OcrResult {
            y: 6,
            ..amount.clone()
        },
        OcrResult {
            height: 4,
            ..amount.clone()
        },
        OcrResult {
            y: 12,
            ..amount.clone()
        },
        OcrResult {
            x: 0,
            ..amount.clone()
        },
        OcrResult {
            x: 100,
            text: "10.021".into(),
            ..amount.clone()
        },
    ] {
        assert_eq!(pair(other), Err(Hold::Ambiguous));
    }
    for left in ["", "USD ", "EUR +123", "1", "JPY"] {
        assert_eq!(
            parsed(Kind::Amount, vec![token(left), amount.clone()]),
            Err(Hold::Ambiguous)
        );
    }
    assert_eq!(
        parsed(Kind::Mixed, vec![usd.clone(), amount.clone()]),
        Err(Hold::Ambiguous)
    );
    assert_eq!(
        parsed(Kind::Amount, vec![usd.clone(), amount.clone(), amount]),
        Err(Hold::Ambiguous)
    );
    assert_eq!(
        parsed(
            Kind::Digits,
            vec![
                token("1"),
                OcrResult {
                    x: 24,
                    ..token("2")
                }
            ]
        ),
        Err(Hold::Ambiguous)
    );
    let right = OcrResult {
        x: 20,
        text: format!("{}.12", "1".repeat(250)),
        ..token("")
    };
    assert_eq!(pair(right), Err(Hold::Ambiguous));
}

#[test]
fn token_extent_and_line_boundaries() {
    let good = OcrResult {
        x: 100,
        y: 14,
        ..token("42")
    };
    assert_eq!(
        parsed(Kind::Digits, vec![good.clone()]).as_deref(),
        Ok("42")
    );
    for word in [
        OcrResult {
            x: -1,
            ..good.clone()
        },
        OcrResult {
            y: -1,
            ..good.clone()
        },
        OcrResult {
            x: 101,
            ..good.clone()
        },
        OcrResult {
            y: 15,
            ..good.clone()
        },
        OcrResult {
            width: 0,
            ..good.clone()
        },
        OcrResult {
            height: 0,
            ..good.clone()
        },
        OcrResult {
            width: u32::MAX,
            ..good.clone()
        },
        OcrResult {
            height: u32::MAX,
            ..good.clone()
        },
    ] {
        assert_eq!(parsed(Kind::Digits, vec![word]), Err(Hold::Ambiguous));
    }
}

#[test]
fn crop_bounds_preserve_sampling_provenance() {
    for (w, h, px, origin, size, sampling) in [
        (3, 6, 6, Origin::Original, (6, 12), Sampling::Enlarged),
        (
            1024,
            128,
            11,
            Origin::Original,
            (2048, 256),
            Sampling::Enlarged,
        ),
        (
            2048,
            256,
            12,
            Origin::Original,
            (2048, 256),
            Sampling::Original,
        ),
        (
            120,
            24,
            10,
            Origin::Repainted,
            (120, 24),
            Sampling::Repainted,
        ),
    ] {
        let crop = encode(Pixels(GrayImage::new(w, h)), px, origin).unwrap();
        assert_eq!(crop.size, size);
        assert_eq!(crop.sampling, sampling);
        assert_eq!(
            image::load_from_memory(&crop.png)
                .unwrap()
                .to_luma8()
                .dimensions(),
            size
        );
    }
    for (w, h, px, reason) in [
        (2, 12, 12, Hold::TooSmall),
        (0, 0, 7, Hold::TooSmall),
        (120, 12, 5, Hold::TooSmall),
        (40, 13, 14, Hold::TooSmall),
        (1025, 128, 11, Hold::Limit),
        (1024, 129, 10, Hold::Limit),
        (2049, 256, 12, Hold::Limit),
        (2048, 257, 13, Hold::Limit),
    ] {
        assert_eq!(
            encode(Pixels(GrayImage::new(w, h)), px, Origin::Original).err(),
            Some(reason)
        );
    }
}

#[test]
fn review_is_help_for_unresolved_non_sensitive_fields_only() {
    for (kind, hint) in [
        (Kind::Korean, Review::SmallLowEffort),
        (Kind::English, Review::SmallLowEffort),
        (Kind::Digits, Review::StrongHighEffort),
        (Kind::Amount, Review::StrongHighEffort),
        (Kind::Identifier, Review::StrongHighEffort),
        (Kind::Mixed, Review::StrongHighEffort),
        (Kind::Code, Review::StrongHighEffort),
    ] {
        for unresolved in [true, false] {
            for sensitive in [true, false] {
                for allowed in [true, false] {
                    let want = if (unresolved, sensitive, allowed) == (true, false, true) {
                        hint
                    } else {
                        Review::Local
                    };
                    assert_eq!(review(kind, unresolved, sensitive, allowed), want);
                }
            }
        }
    }
}

#[tokio::test]
async fn one_retry_only_for_technical_failure_or_no_words() {
    for (first, reason, calls) in [
        (Probe::default(), None, 1),
        (
            Probe {
                error: true,
                ..Probe::default()
            },
            None,
            1,
        ),
        (
            Probe {
                denied: true,
                ..Probe::default()
            },
            Some(Hold::Denied),
            0,
        ),
        (
            Probe {
                response: vec![token("4O")],
                ..Probe::default()
            },
            Some(Hold::Ambiguous),
            0,
        ),
    ] {
        let first = Arc::new(first);
        let other = Arc::new(Probe {
            response: vec![token("40")],
            expected_size: Some((240, 48)),
            ..Probe::default()
        });
        let third = Probe::new("3");
        let mut input = field(Kind::Digits);
        input.glyph_px = 9;
        let result = Reader::default()
            .read(
                input,
                vec![first.local(), first.local(), other.local(), third.local()],
                LIMIT,
            )
            .await;
        assert_eq!((first.count(), other.count(), third.count()), (1, calls, 0));
        if let Some(reason) = reason {
            assert_eq!(result.err(), Some(reason));
        } else {
            let value = result.unwrap();
            assert_eq!(value.attempts, 2);
            assert_eq!(value.device, Device::Cpu);
            assert_eq!(value.sampling, Sampling::Enlarged);
            assert_eq!(
                value.compare(Source {
                    provenance: Provenance::Document,
                    ..source("40")
                }),
                Ok(())
            );
        }
    }
    let empty = Arc::new(Probe::default());
    let failed = Arc::new(Probe {
        error: true,
        ..Probe::default()
    });
    let third = Probe::new("3");
    let reader = Reader::default();
    assert_eq!(
        reader
            .read(
                field(Kind::Digits),
                vec![failed.local(), empty.local(), third.local()],
                LIMIT
            )
            .await
            .err(),
        Some(Hold::Empty)
    );
    assert_eq!(
        reader
            .read(
                field(Kind::Digits),
                vec![empty.local(), failed.local()],
                LIMIT
            )
            .await
            .err(),
        Some(Hold::Failed)
    );
    assert_eq!((failed.count(), empty.count(), third.count()), (2, 2, 0));
}

#[tokio::test]
async fn revocation_during_and_after_inference_supersedes_any_match() {
    let engine = Probe::new("42");
    let reader = Reader::default();
    for deny in [
        CaptureAccess::Ocr,
        CaptureAccess::FullText,
        CaptureAccess::Retain,
        CaptureAccess::CurrentScene,
    ] {
        let mut input = field(Kind::Digits);
        input.permit = CapturePermit::new(Arc::new(Guard {
            deny: Some(deny),
            ..Guard::default()
        }));
        assert_eq!(
            reader.read(input, vec![engine.local()], LIMIT).await.err(),
            Some(Hold::Denied)
        );
    }
    assert_eq!(engine.count(), 0);
    for allowed in 0..=3 {
        let mut input = field(Kind::Digits);
        let checks = AtomicUsize::new(0);
        input.current = Arc::new(move || {
            if checks.fetch_add(1, SeqCst) < allowed {
                Some(KEY)
            } else {
                None
            }
        });
        let result = reader.read(input, vec![engine.local()], LIMIT).await;
        assert_eq!(engine.count(), allowed.saturating_sub(1));
        assert_eq!(
            result.and_then(|value| value.compare(source("42"))),
            Err(Hold::Stale)
        );
    }
    let guard = Arc::new(Guard::default());
    let input = Field {
        permit: CapturePermit::new(guard.clone()),
        ..field(Kind::Digits)
    };
    let value = reader
        .read(input, vec![engine.local()], LIMIT)
        .await
        .unwrap();
    guard.blocked.store(true, SeqCst);
    assert_eq!(value.compare(source("42")), Err(Hold::Denied));
}

#[test]
fn probed_script_sets_are_exact_and_order_includes_setup() {
    use Script::{Code, Digits, Hangul, Latin};
    let probe = Probe::new("1");
    for (kind, scripts) in [
        (Kind::Digits, vec![Digits]),
        (Kind::Code, vec![Code]),
        (Kind::Korean, vec![Hangul]),
        (Kind::English, vec![Latin]),
        (Kind::Amount, vec![Latin, Digits]),
        (Kind::Identifier, vec![Digits, Latin]),
        (Kind::Mixed, vec![Hangul, Digits, Latin]),
    ] {
        let plan = route::order(
            vec![Engine {
                scripts: scripts.clone(),
                ..probe.local()
            }],
            kind,
        )
        .unwrap();
        assert_eq!(plan.len(), 1);
        for missing in &scripts {
            let rest = scripts.iter().copied().filter(|s| s != missing).collect();
            assert_eq!(
                route::order(
                    vec![Engine {
                        scripts: rest,
                        ..probe.local()
                    }],
                    kind
                )
                .err(),
                Some(Hold::Unsupported)
            );
        }
    }
    let ready = Engine {
        cold_start: Duration::from_millis(30),
        ..probe.local()
    };
    assert_eq!(ready.cost(), Duration::from_millis(1));
    let cold = Engine {
        ready: false,
        ..ready
    };
    assert_eq!(cold.cost(), Duration::from_millis(31));
    let faster = Probe::new("2");
    let warm = Engine {
        runtime: Duration::from_millis(29),
        ..faster.local()
    };
    let plan = route::order(vec![cold, warm], Kind::Code).unwrap();
    assert_eq!(plan[0].cost(), Duration::from_millis(29));
    let inventory = |count| (0..count).map(|_| probe.local()).collect();
    assert_eq!(route::order(inventory(16), Kind::Korean).unwrap().len(), 1);
    assert_eq!(
        route::order(inventory(17), Kind::Korean).err(),
        Some(Hold::Limit)
    );
}

#[tokio::test]
async fn elapsed_time_and_unsupported_engines_do_not_authorize_speculative_work() {
    let probe = Probe::new("1");
    let reader = Reader::default();
    let blocked = Engine {
        device: None,
        ..probe.local()
    };
    assert_eq!(
        reader
            .read(field(Kind::Digits), vec![blocked], LIMIT)
            .await
            .err(),
        Some(Hold::Unsupported)
    );
    assert_eq!(
        reader.read(field(Kind::Digits), vec![], LIMIT).await.err(),
        Some(Hold::Unsupported)
    );
    assert_eq!(
        reader
            .read(field(Kind::Digits), vec![probe.local()], Duration::ZERO)
            .await
            .err(),
        Some(Hold::Deadline)
    );
    let cold = Engine {
        cold_start: LIMIT,
        ready: false,
        ..probe.local()
    };
    assert_eq!(
        Reader::default()
            .read(field(Kind::Digits), vec![cold], LIMIT)
            .await
            .err(),
        Some(Hold::Deadline)
    );
    assert_eq!(probe.count(), 0);
}

#[tokio::test]
async fn caller_cancellation_during_last_observation_prevents_dispatch() {
    let reader = Arc::new(Reader::default());
    let probe = Probe::new("42");
    let inventory = vec![probe.local()];
    let started = Arc::new(tokio::sync::Notify::new());
    let (resume, wait) = std::sync::mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let visits = AtomicUsize::new(0);
    let noticed = started.clone();
    let mut input = field(Kind::Digits);
    input.current = Arc::new(move || {
        if visits.fetch_add(1, SeqCst) == 1 {
            noticed.notify_one();
            wait.lock().unwrap().recv_timeout(LIMIT).unwrap();
        }
        Some(KEY)
    });
    let reading = reader.clone();
    let task = tokio::spawn(async move { reading.read(input, inventory, LIMIT).await });
    tokio::time::timeout(LIMIT, started.notified())
        .await
        .unwrap();
    assert_eq!(
        reader
            .read(field(Kind::Digits), vec![probe.local()], LIMIT)
            .await
            .err(),
        Some(Hold::Busy)
    );
    task.abort();
    assert!(task.await.err().unwrap().is_cancelled());
    resume.send(()).unwrap();
    let slot = tokio::time::timeout(LIMIT, reader.slot.acquire())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(probe.count(), 0);
    drop(slot);
}

#[test]
fn drop_erases_pixels_and_every_candidate_even_on_rejection() {
    let mut plane = [0x82u8, 4, 255, 0, 1];
    drop(Pixels(&mut plane[..]));
    assert_eq!(plane, [0; 5]);
    let mut words = [token("A"), token("B"), token("C")];
    drop(verify::Words(&mut words[..]));
    assert!(words.iter().all(|word| word.text.is_empty()));
}
