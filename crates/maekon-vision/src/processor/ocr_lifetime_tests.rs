use super::*;
use maekon_core::config::AppConfig;
use maekon_core::ports::vision::CaptureGuard;
use std::sync::atomic::{AtomicUsize, Ordering};

struct RevokeDuringOcr {
    calls: AtomicUsize,
    limit: usize,
}

impl CaptureGuard for RevokeDuringOcr {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        if matches!(access, CaptureAccess::Ocr)
            && self.calls.fetch_add(1, Ordering::SeqCst) + 1 >= self.limit
        {
            return Err(capture_denied("synthetic OCR grant revoked"));
        }
        Ok(())
    }

    fn config_snapshot(&self) -> Option<Arc<AppConfig>> {
        Some(Arc::new(AppConfig::default_config()))
    }
}

#[tokio::test]
async fn guarded_tesseract_never_overwrites_legacy_input_after_delivery_or_revocation() {
    for limit in [1, 3, 4, usize::MAX] {
        let mut processor = EdgeFrameProcessor::new(8, 4, None);
        let shared = Arc::new(crate::ocr::OcrExtractor::new_with_lang(None, "eng"));
        let image = |w, h| {
            DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                w,
                h,
                image::Rgba([255, 255, 255, 255]),
            ))
        };
        assert_eq!(shared.extract(&image(64, 32)).unwrap(), "");
        assert_eq!(shared.cached_image_dimensions(), Some((64, 32)));
        processor.ocr_extractor = Some(shared.clone());
        let permit = CapturePermit::new(Arc::new(RevokeDuringOcr {
            calls: AtomicUsize::new(0),
            limit,
        }));
        let request = CaptureRequest {
            importance: 0.9,
            ocr_processing_permitted: true,
            trigger_type: "synthetic".into(),
            app_name: "synthetic".into(),
            window_title: "synthetic".into(),
            monitor_id: None,
            app_bundle_id: None,
            window_bounds: None,
            screen_scale_factor: None,
        };
        let result = processor
            .process_frame_inner(Arc::new(image(16, 8)), &request, None, Some(permit))
            .await;
        if limit == usize::MAX {
            assert_eq!(result.unwrap().raw_rgba.unwrap().len(), 16 * 8 * 4);
        } else {
            assert!(matches!(result.unwrap_err(), CoreError::PermissionDenied {
                code: maekon_core::error_codes::PermissionCode::PrivacyDenied,
                message,
            } if message == "capture denied: synthetic OCR grant revoked"));
        }
        assert_eq!(
            shared.cached_image_dimensions(),
            Some((64, 32)),
            "OCR check {limit}"
        );
        assert!(processor.prev_frame.lock().unwrap().is_none());
    }
}
