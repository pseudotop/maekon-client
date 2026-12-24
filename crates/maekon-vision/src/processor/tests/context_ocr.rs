//! Preview OCR reads the captured pixels once and stops when its permit changes.
use super::*;

use crate::processor::context_ocr::read_windows_frame;

#[test]
fn dropping_a_queued_windows_reader_skips_preparation() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let fixture = ProcessorAuthorityFixture::new(false);
    fixture.ocr_allowed.store(true, Ordering::SeqCst);
    let permit = fixture.authority.authorize(None).unwrap();
    let (release, held) = std::sync::mpsc::channel();
    let (ready, started) = tokio::sync::oneshot::channel();
    let blocker = rt.spawn_blocking(move || {
        ready.send(()).unwrap();
        held.recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
    });
    rt.block_on(async {
        started.await.unwrap();
        let (entered, observed) = tokio::sync::oneshot::channel();
        let read = read_windows_frame(make_test_image(16, 8), &permit, move |_, _| {
            entered.send(()).unwrap();
            Ok(String::new())
        });
        // Poll once with the only blocking slot occupied, then drop the reader.
        tokio::select! {
            biased;
            _ = read => panic!("a queued request cannot finish"),
            _ = std::future::ready(()) => {}
        }
        release.send(()).unwrap();
        blocker.await.unwrap();
        // A closed oneshot means the queued recognizer was dropped without entering.
        observed
            .await
            .expect_err("preparation started after cancellation");
    });
}

#[tokio::test]
async fn windows_reader_rechecks_cancellation_and_the_original_grant_after_preparation() {
    for (cancel, replace) in [(false, false), (true, false), (false, true)] {
        let fixture = ProcessorAuthorityFixture::new(false);
        fixture.ocr_allowed.store(true, Ordering::SeqCst);
        let permit = fixture.authority.authorize(None).unwrap();
        let (ready, started) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let (decision, authorized) = tokio::sync::oneshot::channel();
        let mut read = Box::pin(read_windows_frame(
            make_test_image(16, 8),
            &permit,
            move |_, check| {
                check()?;
                ready.send(()).unwrap();
                held.recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap();
                let result = check();
                decision.send(result.is_ok()).unwrap();
                result?;
                Ok("read once".to_owned())
            },
        ));
        tokio::select! {
            _ = &mut read => panic!("reader finished before preparation"),
            result = started => result.unwrap(),
        }
        if replace {
            fixture.replace_grant(2);
            fixture
                .authority
                .authorize(None)
                .unwrap()
                .check(CaptureAccess::Ocr)
                .unwrap();
        }
        if cancel {
            drop(read);
            release.send(()).unwrap();
        } else {
            release.send(()).unwrap();
            if replace {
                assert_capture_privacy_error(
                    read.await.unwrap_err(),
                    "capture denied: synthetic original grant revoked",
                );
            } else {
                assert_eq!(read.await.unwrap(), "read once");
            }
        }
        assert_eq!(authorized.await.unwrap(), !cancel && !replace);
    }
}

#[cfg(target_os = "windows")]
#[test]
fn windows_context_uses_raw_pixels_only_for_the_platform_reader() {
    use crate::native_ocr::FrameOcr;
    let platform = EdgeFrameProcessor::new(8, 4, None);
    assert!(matches!(platform.ocr_provider, Some(FrameOcr::Windows(_))));
    // Even the real platform provider takes the encoded path when injected.
    let injected = platform.with_ocr_provider(crate::native_ocr::create_native_ocr());
    assert!(matches!(injected.ocr_provider, Some(FrameOcr::Provider(_))));
    let configured = injected.with_ocr_languages(vec!["ko-KR".into()]);
    assert!(matches!(
        configured.ocr_provider,
        Some(FrameOcr::Windows(_))
    ));
}

#[tokio::test]
async fn explicit_disable_does_not_recreate_a_native_reader() {
    let fixture = ProcessorAuthorityFixture::new(false);
    fixture.ocr_allowed.store(true, Ordering::SeqCst);
    let processor = fixture.processor().with_ocr_provider(None);
    let permit = fixture.authority.authorize(None).unwrap();
    let preview = processor
        .preview_authorized(None, &permit, true)
        .await
        .unwrap();
    assert!(preview.sample.is_none());
    assert!(!preview.thumbnail.is_empty());
    assert_eq!(fixture.pixel_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn context_ocr_preview_reuses_original_pixels_and_does_not_touch_storage_cache() {
    let fixture = ProcessorAuthorityFixture::new(false);
    let provider = pending_ocr(false);
    let processor = fixture
        .processor()
        .with_capture_authority(fixture.authority.clone())
        .with_ocr_provider(Some(provider.clone()));
    let window = authority_window();
    let permit = processor.begin_capture(Some(&window)).unwrap();
    let preview = processor
        .preview_authorized(window.bounds.as_ref(), &permit, true)
        .await
        .unwrap();
    assert!(!preview.thumbnail.is_empty());
    assert!(
        preview.sample.is_none(),
        "screen consent alone must not request OCR"
    );
    fixture.ocr_allowed.store(true, Ordering::SeqCst);
    let preview = processor
        .preview_authorized(window.bounds.as_ref(), &permit, false)
        .await
        .unwrap();
    assert!(preview.sample.is_none());
    let preview = processor
        .preview_authorized(window.bounds.as_ref(), &permit, true)
        .await
        .unwrap();
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        image::load_from_memory(&preview.thumbnail).unwrap().width(),
        8
    );
    let text = preview
        .sample
        .expect("authorized low-importance preview must deliver OCR input")
        .reader
        .await
        .unwrap()
        .expect("local provider result");
    assert!(!text.is_empty());
    assert!(!text.contains("fixture@example.test"));
    assert_eq!(fixture.pixel_calls.load(Ordering::SeqCst), 3);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert!(processor.prev_frame.lock().unwrap().is_none());
    let preview = processor
        .preview_authorized(None, &permit, true)
        .await
        .unwrap();
    fixture.replace_grant(2);
    assert_capture_privacy_error(
        preview.sample.unwrap().reader.await.unwrap_err(),
        "capture denied: synthetic original grant revoked",
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_capture_privacy_error(
        processor.capture_thumbnail(None).await.unwrap_err(),
        "capture denied: original preview permit required",
    );
    assert_capture_privacy_error(
        processor
            .capture_and_process(&guarded_request(0.2))
            .await
            .unwrap_err(),
        "capture denied: original frame permit required",
    );
    assert_eq!(fixture.pixel_calls.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn context_ocr_drops_completion_when_own_consent_changes_during_read() {
    let fixture = ProcessorAuthorityFixture::new(false);
    fixture.ocr_allowed.store(true, Ordering::SeqCst);
    let provider = pending_ocr(true);
    let processor = fixture
        .processor()
        .with_ocr_provider(Some(provider.clone()));
    let permit = fixture.authority.authorize(None).unwrap();
    let sample = processor
        .preview_authorized(None, &permit, true)
        .await
        .unwrap()
        .sample
        .unwrap();
    let read = tokio::spawn(sample.reader);
    tokio::time::timeout(
        std::time::Duration::from_secs(3),
        provider.entered.notified(),
    )
    .await
    .unwrap();
    fixture.ocr_allowed.store(false, Ordering::SeqCst);
    provider.release.notify_one();
    assert_capture_privacy_error(
        read.await.unwrap().unwrap_err(),
        "capture denied: synthetic text consent withheld",
    );
    assert_eq!(fixture.pixel_calls.load(Ordering::SeqCst), 1);
}

/// Would send the image somewhere else, so it must never receive one.
struct RemoteOcr {
    external: bool,
    endpoints: Vec<&'static str>,
    local_checks_left: Mutex<u8>,
}

#[async_trait]
impl maekon_core::ports::ocr_provider::OcrProvider for RemoteOcr {
    async fn extract_elements(
        &self,
        _: &[u8],
        _: &str,
    ) -> Result<Vec<maekon_core::ports::ocr_provider::OcrResult>, CoreError> {
        panic!("context OCR must stay on this device")
    }
    fn provider_name(&self) -> &str {
        "remote-synthetic-ocr"
    }
    fn is_external(&self) -> bool {
        self.external
    }
    fn egress_endpoint_urls(&self) -> Vec<&str> {
        let mut remaining = self.local_checks_left.lock().unwrap();
        if *remaining > 0 {
            *remaining -= 1;
            return vec![];
        }
        self.endpoints.clone()
    }
}

#[tokio::test]
async fn context_ocr_skips_every_provider_that_could_send_the_image_away() {
    for (external, endpoints) in [
        (true, vec![]),
        (false, vec!["http://127.0.0.1:9/synthetic-ocr"]),
    ] {
        let fixture = ProcessorAuthorityFixture::new(false);
        fixture.ocr_allowed.store(true, Ordering::SeqCst);
        let processor = fixture
            .processor()
            .with_ocr_provider(Some(Arc::new(RemoteOcr {
                external,
                endpoints,
                local_checks_left: Mutex::new(0),
            })));
        let permit = fixture.authority.authorize(None).unwrap();
        let preview = processor
            .preview_authorized(None, &permit, true)
            .await
            .unwrap();
        assert!(!preview.thumbnail.is_empty());
        assert!(preview.sample.is_none(), "external={external}");
    }
}

#[tokio::test]
async fn provider_that_gains_an_endpoint_during_preparation_never_receives_pixels() {
    let fixture = ProcessorAuthorityFixture::new(false);
    fixture.ocr_allowed.store(true, Ordering::SeqCst);
    let processor = fixture
        .processor()
        .with_ocr_provider(Some(Arc::new(RemoteOcr {
            external: false,
            endpoints: vec!["http://127.0.0.1:9/synthetic-ocr"],
            // Local when reserving the preview and starting the deferred reader.
            local_checks_left: Mutex::new(2),
        })));
    let permit = fixture.authority.authorize(None).unwrap();
    let preview = processor
        .preview_authorized(None, &permit, true)
        .await
        .unwrap();
    assert_capture_privacy_error(
        preview.sample.unwrap().reader.await.unwrap_err(),
        "capture denied: context OCR requires a local provider",
    );
}
