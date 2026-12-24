//! Pictures that are stored although nobody has read the text on them (#14609).
//!
//! A screen is stored at full size only after its text was read and the personal data on it was
//! covered (see [`crate::frame_pii`]). Reading every screen costs far more CPU than the client may
//! use, so while a PII filter is on, every other picture is stored too small to read.

use image::DynamicImage;
use maekon_core::config::PiiFilterLevel;
use maekon_core::error::CoreError;
use maekon_core::models::frame::ImagePayload;
use maekon_core::ports::vision::CapturePermit;

use crate::encoder::{self, WebPQuality};

/// A letter needs about 5 px to be readable. This leaves less than 3 px of a letter that is
/// 64 px high, and hides ordinary text even from someone who knows its font, size and place.
const SHRINK: u32 = 24;

/// Screens with more pixels usually show larger letters, so the result is capped as well.
const MAX_WIDTH: u32 = 80;
const MAX_HEIGHT: u32 = 45;

/// PII filter level the capture was permitted under. Without a policy the picture is shrunk.
pub(crate) fn filter_level(permit: &CapturePermit) -> PiiFilterLevel {
    permit
        .config_snapshot()
        .map_or(PiiFilterLevel::Strict, |config| {
            config.privacy.pii_filter_level
        })
}

/// Largest size at which such a picture may be stored, given the size the caller asked for.
pub(crate) fn size_limit(
    level: PiiFilterLevel,
    frame: &DynamicImage,
    wanted: (u32, u32),
) -> (u32, u32) {
    if level == PiiFilterLevel::Off {
        return wanted;
    }
    let shrunk = |length: u32, max: u32| (length / SHRINK).clamp(1, max);
    (
        wanted.0.min(shrunk(frame.width(), MAX_WIDTH)),
        wanted.1.min(shrunk(frame.height(), MAX_HEIGHT)),
    )
}

/// Shrink and encode such a picture. Returns the WebP bytes and the stored size.
pub(crate) fn encode(
    level: PiiFilterLevel,
    frame: &DynamicImage,
    wanted: (u32, u32),
) -> Result<(Vec<u8>, u32, u32), CoreError> {
    let (width, height) = size_limit(level, frame, wanted);
    let small = crate::capture::resize_uncached(frame, width, height)?;
    let bytes = encoder::encode_webp(&small, WebPQuality::Low)?;
    Ok((bytes, small.width(), small.height()))
}

/// The same picture in the form in which captured screens are handed on.
pub(crate) fn payload(
    level: PiiFilterLevel,
    frame: &DynamicImage,
    wanted: (u32, u32),
) -> Result<ImagePayload, CoreError> {
    use base64::Engine as _;
    let (bytes, width, height) = encode(level, frame, wanted)?;
    Ok(ImagePayload::Thumbnail {
        data: base64::engine::general_purpose::STANDARD.encode(bytes),
        width,
        height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use maekon_core::ports::vision::{CaptureAccess, CaptureGuard};
    use std::sync::Arc;

    #[test]
    fn a_filter_limits_the_size() {
        let limit = |level, (width, height), wanted| {
            size_limit(level, &DynamicImage::new_rgba8(width, height), wanted)
        };
        for level in [
            PiiFilterLevel::Basic,
            PiiFilterLevel::Standard,
            PiiFilterLevel::Strict,
        ] {
            assert_eq!(limit(level, (1366, 768), (480, 270)), (56, 32));
            assert_eq!(limit(level, (3840, 2160), (480, 270)), (80, 45));
            assert_eq!(limit(level, (1920, 1080), (8, 4)), (8, 4));
            assert_eq!(limit(level, (10, 10), (480, 270)), (1, 1));
        }
        let off = limit(PiiFilterLevel::Off, (1366, 768), (480, 270));
        assert_eq!(off, (480, 270));
    }

    #[test]
    fn a_capture_without_a_policy_is_filtered() {
        struct NoPolicy;
        impl CaptureGuard for NoPolicy {
            fn check(&self, _: CaptureAccess) -> Result<(), CoreError> {
                Ok(())
            }
        }
        let permit = CapturePermit::new(Arc::new(NoPolicy));
        assert_eq!(filter_level(&permit), PiiFilterLevel::Strict);
    }
}
