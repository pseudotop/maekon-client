//! Regression and counterexample tests for single-permit frame reuse (#12021).

use super::*;
use crate::processor::reuse::encode_legacy_thumbnail_webp;
use crate::ring_buffer::{CaptureRingBuffer, RingFrame};
use maekon_core::ports::vision::CapturePauseState;

struct SequencePixelSource {
    calls: Arc<AtomicUsize>,
    colors: Vec<[u8; 4]>,
    monitor_id: Option<usize>,
}

impl SequencePixelSource {
    fn new(calls: Arc<AtomicUsize>, colors: Vec<[u8; 4]>, monitor_id: Option<usize>) -> Self {
        Self {
            calls,
            colors,
            monitor_id,
        }
    }
}

impl CaptureSource for SequencePixelSource {
    fn capture(
        &self,
        _bounds: Option<&WindowBounds>,
        permit: &CapturePermit,
    ) -> Result<(DynamicImage, Option<usize>), CoreError> {
        let pixels = crate::capture::capture_pixels_authorized(37, permit, &mut || {
            let idx = self.calls.fetch_add(1, Ordering::SeqCst);
            let color = self
                .colors
                .get(idx)
                .copied()
                .or_else(|| self.colors.last().copied())
                .unwrap_or([100, 150, 200, 255]);
            Ok(DynamicImage::ImageRgba8(RgbaImage::from_pixel(
                16,
                8,
                image::Rgba(color),
            )))
        })?;
        Ok((pixels, self.monitor_id))
    }
}

struct SceneControlGuard {
    snapshot: Arc<AppConfig>,
    current_scene_allowed: Arc<AtomicBool>,
    retain_allowed: Arc<AtomicBool>,
    ocr_allowed: Arc<AtomicBool>,
}

impl CaptureGuard for SceneControlGuard {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        match access {
            CaptureAccess::CurrentScene => {
                if self.current_scene_allowed.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(capture_denied("synthetic scene changed"))
                }
            }
            CaptureAccess::Retain => {
                if self.retain_allowed.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(capture_denied("synthetic retain revoked"))
                }
            }
            CaptureAccess::Acquire { display_id } => {
                if display_id != 37 {
                    return Err(capture_denied("synthetic display mismatch"));
                }
                if !self.current_scene_allowed.load(Ordering::SeqCst) {
                    return Err(capture_denied("synthetic scene changed"));
                }
                if !self.retain_allowed.load(Ordering::SeqCst) {
                    return Err(capture_denied("synthetic retain revoked"));
                }
                Ok(())
            }
            CaptureAccess::Ocr | CaptureAccess::FullText => {
                if self.ocr_allowed.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(capture_denied("synthetic text consent withheld"))
                }
            }
        }
    }

    fn display_id(&self) -> Option<u32> {
        Some(37)
    }

    fn config_snapshot(&self) -> Option<Arc<AppConfig>> {
        Some(self.snapshot.clone())
    }
}

fn bounds_primary() -> WindowBounds {
    WindowBounds {
        x: 100,
        y: 80,
        width: 800,
        height: 600,
    }
}

fn bounds_secondary() -> WindowBounds {
    WindowBounds {
        x: 2020,
        y: 80,
        width: 800,
        height: 600,
    }
}

fn make_ring_frame(thumbnail_data: Vec<u8>, title: &str) -> RingFrame {
    RingFrame {
        timestamp: Utc::now(),
        thumbnail_data,
        app_name: "SyntheticApp".into(),
        window_title: title.into(),
        accessibility_elements: Vec::new(),
    }
}

fn sequence_processor(
    colors: Vec<[u8; 4]>,
    monitor_id: Option<usize>,
    authority: Option<Arc<dyn CaptureAuthority>>,
) -> (EdgeFrameProcessor, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(SequencePixelSource::new(calls.clone(), colors, monitor_id));
    let mut processor = EdgeFrameProcessor::new(8, 4, None).with_capture_source(source);
    if let Some(auth) = authority {
        processor = processor.with_capture_authority(auth);
    }
    (processor, calls)
}

fn assert_decoded_pixel_rgb_near(webp_bytes: &[u8], x: u32, y: u32, expected: [u8; 3]) {
    let image = image::load_from_memory_with_format(webp_bytes, image::ImageFormat::WebP)
        .expect("payload must decode as valid WebP");
    let rgba = image.to_rgba8();
    let pixel = rgba.get_pixel(x, y).0;
    for (actual, target) in pixel[..3].iter().zip(expected) {
        assert!(
            actual.abs_diff(target) <= 12,
            "decoded pixel ({x},{y}) channel {actual} deviated from expected {target}"
        );
    }
}

fn assert_decoded_rgb_near(webp_bytes: &[u8], expected: [u8; 3]) {
    assert_decoded_pixel_rgb_near(webp_bytes, 0, 0, expected);
}

fn decode_payload_bytes(frame: &ProcessedFrame) -> Vec<u8> {
    match frame.image_payload.as_ref() {
        Some(ImagePayload::Full { data, .. } | ImagePayload::Thumbnail { data, .. }) => {
            base64::engine::general_purpose::STANDARD
                .decode(data)
                .expect("payload base64 must decode")
        }
        other => panic!("expected a whole picture, got {other:?}"),
    }
}

#[tokio::test]
async fn same_permit_preview_then_capture_reuses_single_grab_without_context_ocr() {
    let fixture = ProcessorAuthorityFixture::new(false);
    let (processor, calls) = sequence_processor(
        vec![[220, 40, 60, 255], [20, 210, 40, 255]],
        Some(2),
        Some(fixture.authority.clone()),
    );

    let bounds = bounds_primary();
    let permit = processor.begin_capture(Some(&authority_window())).unwrap();
    let preview = processor
        .preview_authorized(Some(&bounds), &permit, false)
        .await
        .expect("preview should capture once and populate reuse slot");
    assert!(preview.sample.is_none());
    assert_decoded_rgb_near(&preview.thumbnail, [220, 40, 60]);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(processor.retained_reuse_slot_count(), 1);

    let mut request = guarded_request(0.9);
    request.window_bounds = Some(bounds);
    let processed = processor
        .capture_authorized(&request, &permit)
        .await
        .expect("capture_authorized must reuse the same-permit preview frame");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "same-permit preview -> capture must not trigger a second screen grab"
    );
    assert_eq!(
        processor.retained_reuse_slot_count(),
        0,
        "consuming the slot must leave zero retained transient frames"
    );
    assert_eq!(processed.metadata.monitor_id, Some(2));
    assert_eq!(processed.metadata.resolution, (16, 8));
    assert_decoded_rgb_near(&decode_payload_bytes(&processed), [220, 40, 60]);
}

#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
#[tokio::test]
async fn same_permit_context_preview_reuses_single_grab_for_ocr_and_capture() {
    let fixture = ProcessorAuthorityFixture::new(false);
    fixture.ocr_allowed.store(true, Ordering::SeqCst);
    let provider = pending_ocr(false);
    let (processor, calls) = sequence_processor(
        vec![[30, 180, 240, 255], [240, 30, 30, 255]],
        Some(1),
        Some(fixture.authority.clone()),
    );
    let processor = processor.with_ocr_provider(Some(provider.clone()));

    let bounds = bounds_primary();
    let permit = processor.begin_capture(Some(&authority_window())).unwrap();
    let preview = processor
        .preview_authorized(Some(&bounds), &permit, true)
        .await
        .expect("context preview should succeed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(processor.retained_reuse_slot_count(), 1);

    let sample = preview
        .sample
        .expect("context-enabled preview must emit a deferred OCR reader");
    let context_text = sample
        .reader
        .await
        .expect("context OCR reader should succeed")
        .expect("local OCR provider should produce sanitized text");
    assert!(!context_text.is_empty());
    assert!(!context_text.contains("fixture@example.test"));

    let mut request = guarded_request(0.9);
    request.window_bounds = Some(bounds);
    request.ocr_processing_permitted = true;
    let processed = processor
        .capture_authorized(&request, &permit)
        .await
        .expect("same-permit capture must reuse the context preview frame");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "preview + context OCR + trigger capture under one permit must grab once"
    );
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert_eq!(processed.metadata.monitor_id, Some(1));
    assert_eq!(processed.ocr_regions.len(), 1);
    // PendingOcr places a PII email region at (0..8, 0..4), so #8042 pixel
    // redaction masks (0,0) while the unmasked corner (15,7) retains source pixels.
    assert_decoded_pixel_rgb_near(&decode_payload_bytes(&processed), 15, 7, [30, 180, 240]);
}

#[tokio::test]
async fn same_permit_preview_then_post_event_thumbnail_reuses_single_grab() {
    let fixture = ProcessorAuthorityFixture::new(false);
    let (processor, calls) = sequence_processor(
        vec![[45, 200, 90, 255], [200, 45, 45, 255]],
        Some(0),
        Some(fixture.authority.clone()),
    );

    let bounds = bounds_primary();
    let permit = processor.begin_capture(Some(&authority_window())).unwrap();
    let preview = processor
        .preview_authorized(Some(&bounds), &permit, false)
        .await
        .expect("preview should populate reuse slot");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(processor.retained_reuse_slot_count(), 1);

    let post_thumb = processor
        .thumbnail_authorized(Some(&bounds), &permit)
        .await
        .expect("post-event thumbnail should reuse the preview thumbnail");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "same-permit preview -> thumbnail must not trigger a second grab"
    );
    assert_eq!(post_thumb, preview.thumbnail);
    assert_eq!(processor.retained_reuse_slot_count(), 0);
}

#[tokio::test]
async fn reuse_slot_is_consumed_once_so_subsequent_capture_grabs_fresh_frame() {
    let fixture = ProcessorAuthorityFixture::new(false);
    let (processor, calls) = sequence_processor(
        vec![[210, 50, 50, 255], [50, 210, 50, 255]],
        Some(0),
        Some(fixture.authority.clone()),
    );

    let permit = processor.begin_capture(None).unwrap();
    let _preview = processor
        .preview_authorized(None, &permit, false)
        .await
        .expect("preview capture must succeed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let first = processor
        .capture_authorized(&guarded_request(0.9), &permit)
        .await
        .expect("first capture reuses preview");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_decoded_rgb_near(&decode_payload_bytes(&first), [210, 50, 50]);

    let second = processor
        .capture_authorized(&guarded_request(0.9), &permit)
        .await
        .expect("second capture acquires fresh frame");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_decoded_rgb_near(&decode_payload_bytes(&second), [50, 210, 50]);
}

#[tokio::test]
async fn different_permit_or_pause_aba_regrant_never_reuses_previous_slot() {
    let fixture = ProcessorAuthorityFixture::new(false);
    let (processor, calls) = sequence_processor(
        vec![
            [230, 30, 30, 255],
            [30, 230, 30, 255],
            [30, 30, 230, 255],
            [230, 230, 30, 255],
        ],
        Some(0),
        Some(fixture.authority.clone()),
    );

    // Case 1: distinct grant minted directly (simulating pause/resume ABA without begin_capture).
    let permit_a = processor.begin_capture(None).unwrap();
    let _preview_a = processor
        .preview_authorized(None, &permit_a, false)
        .await
        .expect("preview A must succeed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(processor.retained_reuse_slot_count(), 1);

    fixture.replace_grant(2);
    let permit_b = fixture.authority.authorize(None).unwrap();
    assert!(!permit_a.same_grant(&permit_b));

    let captured_b = processor
        .capture_authorized(&guarded_request(0.9), &permit_b)
        .await
        .expect("fresh grant must acquire its own frame");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "a different CapturePermit must never reuse an earlier slot"
    );
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert_decoded_rgb_near(&decode_payload_bytes(&captured_b), [30, 230, 30]);

    // Case 2: begin_capture clears any retained slot immediately before authorization.
    let _preview_b = processor
        .preview_authorized(None, &permit_b, false)
        .await
        .expect("preview B must populate slot");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(processor.retained_reuse_slot_count(), 1);

    fixture.replace_grant(3);
    let permit_c = processor.begin_capture(None).unwrap();
    assert_eq!(
        processor.retained_reuse_slot_count(),
        0,
        "begin_capture must immediately discard and zeroize any prior slot"
    );
    let thumb_c = processor
        .thumbnail_authorized(None, &permit_c)
        .await
        .expect("new tick thumbnail must acquire fresh pixels");
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_decoded_rgb_near(&thumb_c, [230, 230, 30]);
}

#[tokio::test]
async fn different_window_bounds_discards_slot_and_acquires_fresh_frame() {
    let fixture = ProcessorAuthorityFixture::new(false);
    let (processor, calls) = sequence_processor(
        vec![
            [220, 40, 40, 255],
            [40, 220, 40, 255],
            [40, 40, 220, 255],
            [220, 220, 40, 255],
        ],
        Some(0),
        Some(fixture.authority.clone()),
    );

    let permit = processor.begin_capture(None).unwrap();
    let _preview = processor
        .preview_authorized(Some(&bounds_primary()), &permit, false)
        .await
        .expect("preview on primary bounds must succeed");
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let mut req = guarded_request(0.9);
    req.window_bounds = Some(bounds_secondary());
    let frame = processor
        .capture_authorized(&req, &permit)
        .await
        .expect("mismatched bounds must acquire a fresh frame");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "capture_authorized with different bounds must not reuse primary-bounds slot"
    );
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert_decoded_rgb_near(&decode_payload_bytes(&frame), [40, 220, 40]);

    let _preview2 = processor
        .preview_authorized(Some(&bounds_primary()), &permit, false)
        .await
        .expect("second preview must populate slot");
    assert_eq!(calls.load(Ordering::SeqCst), 3);

    let thumb = processor
        .thumbnail_authorized(Some(&bounds_secondary()), &permit)
        .await
        .expect("mismatched thumbnail bounds must acquire a fresh thumbnail");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "thumbnail_authorized with different bounds must not reuse slot"
    );
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert_decoded_rgb_near(&thumb, [220, 220, 40]);
}

#[tokio::test]
async fn revoked_same_permit_blocks_reuse_and_purges_slot_for_scene_and_retain() {
    for (revoke_scene, target_thumbnail) in
        [(true, false), (false, false), (true, true), (false, true)]
    {
        let mut config = AppConfig::default_config();
        config.vision.thumbnail_width = 8;
        config.vision.thumbnail_height = 4;
        let current_scene_allowed = Arc::new(AtomicBool::new(true));
        let retain_allowed = Arc::new(AtomicBool::new(true));
        let ocr_allowed = Arc::new(AtomicBool::new(false));
        let permit = CapturePermit::new(Arc::new(SceneControlGuard {
            snapshot: Arc::new(config),
            current_scene_allowed: current_scene_allowed.clone(),
            retain_allowed: retain_allowed.clone(),
            ocr_allowed,
        }));

        let calls = Arc::new(AtomicUsize::new(0));
        let source = Arc::new(SequencePixelSource::new(
            calls.clone(),
            vec![[180, 90, 45, 255]],
            Some(0),
        ));
        let processor = EdgeFrameProcessor::new(8, 4, None).with_capture_source(source);

        let bounds = bounds_primary();
        let _preview = processor
            .preview_authorized(Some(&bounds), &permit, false)
            .await
            .expect("initial preview must populate slot");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(processor.retained_reuse_slot_count(), 1);

        if revoke_scene {
            current_scene_allowed.store(false, Ordering::SeqCst);
        } else {
            retain_allowed.store(false, Ordering::SeqCst);
        }

        let expected_msg = if revoke_scene {
            "capture denied: synthetic scene changed"
        } else {
            "capture denied: synthetic retain revoked"
        };

        if target_thumbnail {
            let err = processor
                .thumbnail_authorized(Some(&bounds), &permit)
                .await
                .unwrap_err();
            assert_capture_privacy_error(err, expected_msg);
        } else {
            let mut req = guarded_request(0.9);
            req.window_bounds = Some(bounds);
            let err = processor
                .capture_authorized(&req, &permit)
                .await
                .unwrap_err();
            assert_capture_privacy_error(err, expected_msg);
        }

        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "revoked reuse attempt must not acquire new pixels"
        );
        assert_eq!(
            processor.retained_reuse_slot_count(),
            0,
            "revoked reuse attempt must immediately purge and zeroize the slot"
        );
    }
}

#[tokio::test]
async fn dropping_root_permit_evicts_reuse_slot_immediately_despite_retained_clones() {
    let mut config = AppConfig::default_config();
    config.vision.thumbnail_width = 8;
    config.vision.thumbnail_height = 4;
    let permit = CapturePermit::new(Arc::new(SceneControlGuard {
        snapshot: Arc::new(config),
        current_scene_allowed: Arc::new(AtomicBool::new(true)),
        retain_allowed: Arc::new(AtomicBool::new(true)),
        ocr_allowed: Arc::new(AtomicBool::new(false)),
    }));
    let (processor, _calls) = sequence_processor(vec![[90, 140, 210, 255]], Some(0), None);

    let ring = CaptureRingBuffer::new(6, 2, 0.5);
    let mut retained_history = Vec::new();
    let grant_weak = permit.downgrade_grant();
    let tick_weak = permit
        .downgrade_tick_scope()
        .expect("root permit must own a tick scope");
    let preview = processor
        .preview_authorized(None, &permit, false)
        .await
        .expect("preview must populate slot");
    let frame_weak = processor
        .downgrade_reuse_frame()
        .expect("populated reuse slot must expose source frame Arc");
    assert_eq!(processor.retained_reuse_slot_count(), 1);
    assert!(frame_weak.upgrade().is_some());

    // Mirror production monitor_phases/monitor.rs: ring buffer, ContextOcr,
    // AuthorizedFrameStorage, and pixel_origin all keep cloned permits past tick end.
    ring.push_authorized(
        make_ring_frame(preview.thumbnail, "SyntheticTitle"),
        permit.clone(),
    )
    .unwrap();
    retained_history.push(permit.clone());
    retained_history.push(permit.clone());

    // Non-trigger tick ends: root tick_permit drops while ring + history clones stay alive.
    drop(permit);
    assert!(
        grant_weak.is_alive(),
        "ring buffer and history clones keep the revocable grant alive"
    );
    assert!(
        !tick_weak.is_alive(),
        "dropping the root permit must end the single-tick reuse scope immediately"
    );
    assert_eq!(
        processor.retained_reuse_slot_count(),
        0,
        "unused reuse slot must clear immediately at tick end even with retained clones"
    );
    assert!(
        frame_weak.upgrade().is_none(),
        "captured source pixels must be released immediately at tick end"
    );

    assert_eq!(ring.len(), 1);
    assert_eq!(retained_history.len(), 2);
    drop((ring, retained_history));
    assert!(
        !grant_weak.is_alive(),
        "reuse slot must hold only weak tokens and never extend grant lifetime"
    );
}

#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
#[tokio::test]
async fn dropped_context_ocr_sample_and_root_permit_release_pixels_with_ring_clones() {
    let fixture = ProcessorAuthorityFixture::new(false);
    fixture.ocr_allowed.store(true, Ordering::SeqCst);
    let (processor, _calls) = sequence_processor(
        vec![[40, 160, 220, 255]],
        Some(0),
        Some(fixture.authority.clone()),
    );
    let processor = processor.with_ocr_provider(Some(pending_ocr(false)));

    let ring = CaptureRingBuffer::new(6, 2, 0.5);
    let bounds = bounds_primary();
    let origin = processor.begin_capture(Some(&authority_window())).unwrap();
    let grant_weak = origin.downgrade_grant();
    let tick_weak = origin
        .downgrade_tick_scope()
        .expect("begin_capture must mint a root tick scope");
    let preview = processor
        .preview_authorized(Some(&bounds), &origin, true)
        .await
        .expect("context preview must succeed");
    let frame_weak = processor
        .downgrade_reuse_frame()
        .expect("context preview must store shared source pixels in reuse slot");
    assert_eq!(
        frame_weak.strong_count(),
        2,
        "source pixels are shared only between reuse_slot and ContextOcrSample.reader"
    );

    ring.push_authorized(
        make_ring_frame(preview.thumbnail, "StaticScreen"),
        origin.clone(),
    )
    .unwrap();
    let context_ocr_previous = origin.clone();

    // #14552: static screen / cancellation drops the deferred OCR sample without polling.
    drop(preview.sample.expect("context sample must be present"));
    assert_eq!(frame_weak.strong_count(), 1);

    // Non-trigger tick finishes: root origin drops while ring + ContextOcr keep clones.
    drop(origin);
    assert!(grant_weak.is_alive());
    assert!(!tick_weak.is_alive());
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert_eq!(frame_weak.strong_count(), 0);
    assert!(
        frame_weak.upgrade().is_none(),
        "high-res source pixels must be released immediately after tick end despite ring clones"
    );

    assert_eq!(ring.len(), 1);
    context_ocr_previous
        .check(CaptureAccess::Retain)
        .expect("historical ContextOcr clone retains valid authority");
    drop((ring, context_ocr_previous));
    assert!(!grant_weak.is_alive());
}

#[tokio::test]
async fn flush_pre_event_then_pause_veto_evicts_slot_despite_storage_permit_clone() {
    struct PauseOriginGuard {
        pause: Arc<CapturePauseState>,
        origin: u64,
        snapshot: Arc<AppConfig>,
    }
    impl CaptureGuard for PauseOriginGuard {
        fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
            if matches!(access, CaptureAccess::Acquire { display_id } if display_id != 37) {
                return Err(capture_denied("synthetic display mismatch"));
            }
            self.pause.check(self.origin)
        }
        fn display_id(&self) -> Option<u32> {
            Some(37)
        }
        fn config_snapshot(&self) -> Option<Arc<AppConfig>> {
            Some(self.snapshot.clone())
        }
    }

    let pause = Arc::new(CapturePauseState::new(Arc::new(AtomicBool::new(false))));
    let mut config = AppConfig::default_config();
    config.vision.thumbnail_width = 8;
    config.vision.thumbnail_height = 4;
    let origin = CapturePermit::new(Arc::new(PauseOriginGuard {
        pause: pause.clone(),
        origin: pause.snapshot().unwrap(),
        snapshot: Arc::new(config),
    }));
    let (processor, _calls) = sequence_processor(vec![[210, 80, 120, 255]], Some(0), None);
    let ring = CaptureRingBuffer::new(6, 2, 0.5);

    let grant_weak = origin.downgrade_grant();
    let tick_weak = origin
        .downgrade_tick_scope()
        .expect("root permit must own a tick scope");
    let preview = processor
        .preview_authorized(Some(&bounds_primary()), &origin, false)
        .await
        .expect("preview must populate slot");
    let frame_weak = processor
        .downgrade_reuse_frame()
        .expect("slot must hold captured source frame");
    ring.push_authorized(
        make_ring_frame(preview.thumbnail, "Balance"),
        origin.clone(),
    )
    .unwrap();

    // flush_pre_event writes buffered frames and AuthorizedFrameStorage.latest keeps a clone.
    let flushed = ring.flush_authorized(0.9, &origin).unwrap();
    assert_eq!(flushed.len(), 1);
    let storage_latest_clone = flushed[0].permit.clone();

    // Pause toggles right before handle_frame_capture calls capture_authorized (#8045 B3).
    assert!(pause.toggle().unwrap());
    ring.clear();
    drop(origin);

    assert!(
        grant_weak.is_alive(),
        "AuthorizedFrameStorage.latest still retains a cloned permit"
    );
    assert!(!tick_weak.is_alive());
    assert_eq!(
        processor.retained_reuse_slot_count(),
        0,
        "paused tick must immediately evict and zeroize reuse_slot"
    );
    assert!(
        frame_weak.upgrade().is_none(),
        "captured pixels must be released from RAM immediately after pause veto"
    );
    assert_capture_privacy_error(
        storage_latest_clone
            .check(CaptureAccess::Retain)
            .unwrap_err(),
        "capture denied: capture paused",
    );
    drop((storage_latest_clone, flushed));
    assert!(!grant_weak.is_alive());
}

#[tokio::test]
async fn cloned_permit_cannot_open_or_consume_reuse_slot_and_explicit_clear_evicts() {
    let fixture = ProcessorAuthorityFixture::new(false);
    let (processor, calls) = sequence_processor(
        vec![
            [200, 40, 40, 255],
            [40, 200, 40, 255],
            [40, 40, 200, 255],
            [200, 200, 40, 255],
            [200, 40, 200, 255],
            [40, 200, 200, 255],
            [180, 120, 60, 255],
        ],
        Some(0),
        Some(fixture.authority.clone()),
    );

    let origin = processor.begin_capture(None).unwrap();
    let cloned = origin.clone();
    assert!(origin.has_tick_scope());
    assert!(!cloned.has_tick_scope());

    // Negative control 1: preview with a cloned permit never opens the reuse slot.
    let _ = processor
        .preview_authorized(None, &cloned, false)
        .await
        .expect("cloned permit preview still produces a thumbnail");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    let _ = processor
        .capture_authorized(&guarded_request(0.9), &cloned)
        .await
        .expect("capture after cloned preview acquires a fresh frame");
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // Negative control 2: cloned permit cannot consume a root-owned slot for capture or thumbnail.
    let _ = processor
        .preview_authorized(None, &origin, false)
        .await
        .expect("root permit preview populates slot");
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(processor.retained_reuse_slot_count(), 1);
    let cap_frame = processor
        .capture_authorized(&guarded_request(0.9), &cloned)
        .await
        .expect("cloned permit must not reuse root slot");
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert_decoded_rgb_near(&decode_payload_bytes(&cap_frame), [200, 200, 40]);

    let _ = processor
        .preview_authorized(None, &origin, false)
        .await
        .expect("root permit preview populates slot for thumbnail check");
    assert_eq!(calls.load(Ordering::SeqCst), 5);
    assert_eq!(processor.retained_reuse_slot_count(), 1);
    let thumb = processor
        .thumbnail_authorized(None, &cloned)
        .await
        .expect("cloned permit must not reuse root thumbnail slot");
    assert_eq!(calls.load(Ordering::SeqCst), 6);
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert_decoded_rgb_near(&thumb, [40, 200, 200]);

    // Explicit trait cleanup path clears and releases the slot while root permit stays alive.
    let _ = processor
        .preview_authorized(None, &origin, false)
        .await
        .expect("root permit preview populates slot before explicit clear");
    let frame_weak = processor
        .downgrade_reuse_frame()
        .expect("slot must contain captured frame");
    assert_eq!(processor.retained_reuse_slot_count(), 1);
    let trait_processor: &dyn FrameProcessor = &processor;
    trait_processor.clear_transient_reuse();
    assert_eq!(processor.retained_reuse_slot_count(), 0);
    assert!(frame_weak.upgrade().is_none());
}

#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
#[test]
fn cancelling_queued_shared_arc_windows_reader_releases_pixel_ref_immediately() {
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
        let shared = Arc::new(make_test_image(16, 8));
        let reader_ref = Arc::clone(&shared);
        assert_eq!(Arc::strong_count(&shared), 2);
        let (entered, observed) = tokio::sync::oneshot::channel();
        let read =
            crate::processor::context_ocr::read_windows_frame(reader_ref, &permit, move |_, _| {
                entered.send(()).unwrap();
                Ok(String::new())
            });
        tokio::select! {
            biased;
            _ = read => panic!("a queued request cannot finish"),
            _ = std::future::ready(()) => {}
        }
        assert_eq!(
            Arc::strong_count(&shared),
            1,
            "dropping the queued reader must release its Arc pixel reference immediately"
        );
        release.send(()).unwrap();
        blocker.await.unwrap();
        let recv_err = observed.await.unwrap_err();
        assert_eq!(recv_err.to_string(), "channel closed");
    });
}

#[test]
fn legacy_thumbnail_direct_webp_matches_valid_webp_without_base64_roundtrip() {
    let img = DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        64,
        32,
        image::Rgba([75, 130, 195, 255]),
    ));
    let direct = encode_legacy_thumbnail_webp(&img, 16, 8)
        .expect("direct WebP thumbnail encoding must succeed");
    assert!(direct.len() > 12);
    assert_eq!(&direct[..4], b"RIFF");
    assert_eq!(&direct[8..12], b"WEBP");

    let expected_thumb = thumbnail::resize_to_fit(&img, 16, 8).unwrap();
    let expected_bytes = encoder::encode_webp(&expected_thumb, WebPQuality::Low).unwrap();
    assert_eq!(direct, expected_bytes);
    assert_decoded_rgb_near(&direct, [75, 130, 195]);
}
