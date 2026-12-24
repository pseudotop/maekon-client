//! Local OCR on the original physical pixels, only if the scheduler reserves a refresh.
use super::*;
#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
use crate::native_ocr::FrameOcr;
use maekon_core::ports::vision::{CapturePreview, ContextOcrSample};
use std::hash::{BuildHasher, Hasher, RandomState};
use std::sync::OnceLock;
use zeroize::Zeroize;

const TILE: usize = 32;

// Session-local fingerprints, never logged or persisted. Include dimensions so
// changes in backing scale or partial edge tiles cannot alias a prior layout.
fn signature(frame: &DynamicImage) -> Vec<u64> {
    static KEY: OnceLock<RandomState> = OnceLock::new();
    let key = KEY.get_or_init(RandomState::new);
    let pixels = frame.to_luma8();
    let (w, h) = (pixels.width() as usize, pixels.height() as usize);
    let mut tiles = Vec::with_capacity(w.div_ceil(TILE) * h.div_ceil(TILE) + 1);
    tiles.push(key.hash_one((w, h)));
    for top in (0..h).step_by(TILE) {
        for left in (0..w).step_by(TILE) {
            let mut hasher = key.build_hasher();
            for row in top..(top + TILE).min(h) {
                hasher.write(&pixels.as_raw()[row * w + left..row * w + (left + TILE).min(w)]);
            }
            tiles.push(hasher.finish());
        }
    }
    tiles
}

/// Context OCR follows every window change, so its image never leaves this
/// device. The provider is asked again right before it receives the image.
#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
pub(super) fn stays_on_device(reader: &FrameOcr) -> bool {
    let provider = reader.as_provider();
    !provider.is_external() && provider.egress_endpoint_urls().is_empty()
}

// The injected recognizer lets every test host exercise cancellation without WinRT.
#[cfg(all(
    any(target_os = "windows", test),
    feature = "native-vision",
    not(feature = "ocr")
))]
pub(super) async fn read_windows_frame(
    frame: impl Into<Arc<DynamicImage>>,
    permit: &CapturePermit,
    recognize: impl FnOnce(DynamicImage, &dyn Fn() -> Result<(), CoreError>) -> Result<String, CoreError>
        + Send
        + 'static,
) -> Result<String, CoreError> {
    // Dropping a blocking task's handle does not cancel it. Only the awaiting
    // reader owns the queued pixels. Take them once and release the lock before
    // preparing the bitmap, so a timeout can also invalidate that work.
    let request = Arc::new(Mutex::new(Some((frame.into(), permit.clone()))));
    let pending = Arc::downgrade(&request);
    let result = tokio::task::spawn_blocking(move || {
        let cancelled = || capture_denied("context OCR reader cancelled");
        let (frame, guard) = pending
            .upgrade()
            .and_then(|slot| slot.lock().ok()?.take())
            .ok_or_else(cancelled)?;
        let active = || pending.upgrade().map(drop).ok_or_else(cancelled);
        active()?;
        let owned = Arc::try_unwrap(frame).unwrap_or_else(|shared| (*shared).clone());
        recognize(owned, &|| {
            // This is the final gate before WinRT. Recognition already started
            // by the OS may still finish after the reader is dropped.
            active()?;
            guard.check(CaptureAccess::CurrentScene)?;
            guard.check(CaptureAccess::Ocr)?;
            active()
        })
    })
    .await;
    drop(request);
    result.map_err(|_| capture_denied("context OCR task unavailable"))?
}

#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
async fn read_context(
    reader: FrameOcr,
    frame: Arc<DynamicImage>,
    permit: &CapturePermit,
) -> Result<String, CoreError> {
    match reader {
        #[cfg(target_os = "windows")]
        FrameOcr::Windows(ocr) => {
            read_windows_frame(frame, permit, move |frame, authorize| {
                ocr.context_text(frame, authorize)
            })
            .await
        }
        provider @ FrameOcr::Provider(_) => {
            let input = tokio::task::spawn_blocking(move || {
                encoder::encode_webp(&frame, WebPQuality::High)
            })
            .await
            .map_err(|_| capture_denied("context encoding unavailable"))??;
            permit.check(CaptureAccess::CurrentScene)?;
            permit.check(CaptureAccess::Ocr)?;
            // An injected provider can change its destination while encoding.
            if !stays_on_device(&provider) {
                return Err(capture_denied("context OCR requires a local provider"));
            }
            let results = provider
                .as_provider()
                .extract_elements(&input, "webp")
                .await?;
            Ok(results
                .into_iter()
                .map(|r| r.text)
                .collect::<Vec<_>>()
                .join(" "))
        }
    }
}

impl EdgeFrameProcessor {
    pub(super) async fn preview(
        &self,
        bounds: Option<maekon_core::models::context::WindowBounds>,
        permit: &CapturePermit,
    ) -> Result<CapturePreview, CoreError> {
        let policy = permit
            .config_snapshot()
            .ok_or_else(|| capture_denied("missing preview policy"))?;
        let level = policy.privacy.pii_filter_level;
        let origin = permit.clone();
        let source = self.authorized_capture.clone();
        let (width, height) = (self.thumbnail_width, self.thumbnail_height);
        let (mut thumbnail, frame, monitor_id, signature, sampled_at) =
            tokio::task::spawn_blocking(move || {
                origin.check(CaptureAccess::Ocr)?;
                let at = std::time::Instant::now();
                let (frame, monitor_id) = source.capture(bounds.as_ref(), &origin)?;
                origin.check(CaptureAccess::Retain)?;
                let (mut bytes, _, _) =
                    crate::unread_picture::encode(level, &frame, (width, height))?;
                if let Err(error) = origin.check(CaptureAccess::Ocr) {
                    bytes.zeroize();
                    return Err(error);
                }
                let tiles = signature(&frame);
                Ok::<_, CoreError>((bytes, Arc::new(frame), monitor_id, tiles, at))
            })
            .await
            .map_err(|_| capture_denied("preview worker unavailable"))??;
        if let Err(error) = permit.check(CaptureAccess::Ocr) {
            thumbnail.zeroize();
            return Err(error);
        }
        if let Err(error) = self.reuse_slot.store(
            permit,
            bounds,
            Arc::clone(&frame),
            monitor_id,
            thumbnail.clone(),
            (width, height),
        ) {
            thumbnail.zeroize();
            return Err(error);
        }
        let origin = permit.clone();
        #[cfg(feature = "ocr")]
        let extractor = self.ocr_extractor.clone();
        #[cfg(all(feature = "native-vision", not(feature = "ocr")))]
        let provider = self.ocr_provider.clone();
        let reader = Box::pin(async move {
            origin.check(CaptureAccess::CurrentScene)?;
            origin.check(CaptureAccess::Ocr)?;
            #[cfg(feature = "ocr")]
            let text = {
                let Some(shared) = extractor else {
                    return Ok(None);
                };
                let guard = origin.clone();
                tokio::task::spawn_blocking(move || {
                    let engine = crate::ocr::OcrExtractor::new_with_lang(
                        shared.tessdata_path().cloned(),
                        shared.lang(),
                    );
                    guard.check(CaptureAccess::Ocr)?;
                    engine.extract(&frame).map_err(CoreError::from)
                })
                .await
                .map_err(|_| capture_denied("context OCR task unavailable"))??
            };
            #[cfg(all(feature = "native-vision", not(feature = "ocr")))]
            let text = {
                let Some(provider) = provider.filter(stays_on_device) else {
                    return Ok(None);
                };
                read_context(provider, frame, &origin).await?
            };
            #[cfg(not(any(feature = "ocr", feature = "native-vision")))]
            let text = {
                drop(frame);
                String::new()
            };
            origin.check(CaptureAccess::Ocr)?;
            Ok(Some(privacy::sanitize_title_with_level(&text, level)))
        });
        Ok(CapturePreview {
            thumbnail,
            sample: Some(ContextOcrSample {
                signature,
                sampled_at,
                reader,
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_tile_detects_one_small_glyph_before_thumbnail_resizing() {
        let mut pixels = image::GrayImage::new(1920, 1080);
        let old = signature(&DynamicImage::ImageLuma8(pixels.clone()));
        pixels.put_pixel(1050, 202, image::Luma([255]));
        let now = signature(&DynamicImage::ImageLuma8(pixels));
        assert_eq!(old.iter().zip(now).filter(|(a, b)| **a != *b).count(), 1);
    }
}
