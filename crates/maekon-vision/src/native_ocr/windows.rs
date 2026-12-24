//! Windows native OCR via WinRT `Windows.Media.Ocr.OcrEngine`.
//!
//! Available since Windows 10 1507. GPU-accelerated, zero external
//! dependencies — uses the OS-shipped language packs from the user profile.
//!
//! WinRT async operations (`IAsyncOperation`) are resolved synchronously
//! via `.join()` inside a `spawn_blocking` context. The `windows` crate
//! auto-initializes COM MTA on first WinRT factory activation.
//!
//! Stock Windows' WIC (`Windows::Graphics::Imaging::BitmapDecoder`) has no
//! built-in WebP codec, so WebP frames from the capture pipeline
//! (`processor.rs`) cannot be decoded via `BitmapDecoder::CreateAsync` —
//! that call errors on every WebP frame, producing zero OCR regions on
//! every capture (#7574). WebP input is instead decoded ourselves via the
//! platform-independent `super::webp_decode::decode_to_rgba` helper and
//! handed to WinRT as a raw BGRA8 pixel buffer
//! (`SoftwareBitmap::CreateCopyWithAlphaFromBuffer`), bypassing WIC
//! entirely for that format. Formats WIC already ships a codec for (PNG,
//! BMP, JPEG, ...) keep using the original `BitmapDecoder` path.

use async_trait::async_trait;
use maekon_core::error::CoreError;
use maekon_core::ports::ocr_provider::{OcrProvider, OcrResult};
use windows::Graphics::Imaging::SoftwareBitmap;
use windows::Media::Ocr::{OcrEngine, OcrResult as WinRtResult};

/// Windows WinRT native OCR provider.
#[derive(Clone)]
pub(crate) struct WindowsNativeOcr;

impl WindowsNativeOcr {
    pub(super) fn new(_languages: &[String]) -> Self {
        // Windows uses the language packs from the user's profile.
        Self
    }

    fn engine() -> Result<OcrEngine, CoreError> {
        OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| CoreError::OcrError {
            code: maekon_core::error_codes::ProviderCode::OcrFailed,
            message: format!("OcrEngine creation failed: {e}"),
        })
    }

    fn recognize(engine: &OcrEngine, bitmap: &SoftwareBitmap) -> Result<WinRtResult, CoreError> {
        engine
            .RecognizeAsync(bitmap)
            .map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("RecognizeAsync failed: {e}"),
            })?
            .join()
            .map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("RecognizeAsync get failed: {e}"),
            })
    }

    /// Context has no coordinate contract. Keep WinRT's original line order
    /// and spaces, and recheck the permit after all image preparation (#14552).
    #[cfg(not(feature = "ocr"))]
    pub(crate) fn context_text(
        &self,
        frame: image::DynamicImage,
        authorize: impl FnOnce() -> Result<(), CoreError>,
    ) -> Result<String, CoreError> {
        let engine = Self::engine()?;
        let limit = OcrEngine::MaxImageDimension().map_err(context_error)?;
        let (width, height, pixels) = context_pixels(frame, limit)?;
        let bitmap = Self::rgba_bitmap(width, height, pixels)?;
        authorize()?;
        let result = Self::recognize(&engine, &bitmap)?;
        let lines = result.Lines().map_err(context_error)?;
        let mut text = Vec::new();
        for line in &lines {
            text.push(line.Text().map_err(context_error)?.to_string_lossy());
        }
        Ok(text.join("\n"))
    }

    /// Word-level GUI and redaction consumers need original pixel coordinates.
    fn recognize_text_blocking(
        image_data: &[u8],
        image_format: &str,
    ) -> Result<Vec<OcrResult>, CoreError> {
        let engine = Self::engine()?;
        let bitmap = Self::decode_to_software_bitmap(image_data, image_format)?;
        let ocr_result = Self::recognize(&engine, &bitmap)?;
        let mut results = Vec::new();
        let lines = ocr_result.Lines().map_err(|e| CoreError::OcrError {
            code: maekon_core::error_codes::ProviderCode::OcrFailed,
            message: format!("Lines failed: {e}"),
        })?;
        for line in &lines {
            let words = line.Words().map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("Words failed: {e}"),
            })?;
            for word in &words {
                let text = word
                    .Text()
                    .map_err(|e| CoreError::OcrError {
                        code: maekon_core::error_codes::ProviderCode::OcrFailed,
                        message: format!("Text failed: {e}"),
                    })?
                    .to_string_lossy();
                let rect = word.BoundingRect().map_err(|e| CoreError::OcrError {
                    code: maekon_core::error_codes::ProviderCode::OcrFailed,
                    message: format!("BoundingRect failed: {e}"),
                })?;
                results.push(OcrResult {
                    text,
                    x: rect.X.round() as i32,
                    y: rect.Y.round() as i32,
                    width: rect.Width.round() as u32,
                    height: rect.Height.round() as u32,
                    confidence: 1.0, // WinRT OCR does not expose per-word confidence
                });
            }
        }

        Ok(results)
    }

    /// Decode `image_data` (encoded as `image_format`) into a WinRT
    /// `SoftwareBitmap` ready for `OcrEngine::RecognizeAsync`.
    ///
    /// WebP frames route through `webp_to_software_bitmap` (manual decode,
    /// since WIC has no WebP codec — #7574). Every other format keeps using
    /// the original `InMemoryRandomAccessStream` + `BitmapDecoder` path,
    /// which WIC natively supports (PNG, BMP, JPEG, ...).
    fn decode_to_software_bitmap(
        image_data: &[u8],
        image_format: &str,
    ) -> Result<windows::Graphics::Imaging::SoftwareBitmap, CoreError> {
        if image_format.eq_ignore_ascii_case("webp") {
            return Self::webp_to_software_bitmap(image_data);
        }

        // Write bytes into InMemoryRandomAccessStream, then decode via BitmapDecoder.
        let stream = windows::Storage::Streams::InMemoryRandomAccessStream::new().map_err(|e| {
            CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("Stream creation failed: {e}"),
            }
        })?;
        {
            let writer =
                windows::Storage::Streams::DataWriter::CreateDataWriter(&stream).map_err(|e| {
                    CoreError::OcrError {
                        code: maekon_core::error_codes::ProviderCode::OcrFailed,
                        message: format!("DataWriter failed: {e}"),
                    }
                })?;
            writer
                .WriteBytes(image_data)
                .map_err(|e| CoreError::OcrError {
                    code: maekon_core::error_codes::ProviderCode::OcrFailed,
                    message: format!("WriteBytes failed: {e}"),
                })?;
            writer
                .StoreAsync()
                .map_err(|e| CoreError::OcrError {
                    code: maekon_core::error_codes::ProviderCode::OcrFailed,
                    message: format!("StoreAsync failed: {e}"),
                })?
                .join()
                .map_err(|e| CoreError::OcrError {
                    code: maekon_core::error_codes::ProviderCode::OcrFailed,
                    message: format!("StoreAsync get failed: {e}"),
                })?;
            writer
                .FlushAsync()
                .map_err(|e| CoreError::OcrError {
                    code: maekon_core::error_codes::ProviderCode::OcrFailed,
                    message: format!("FlushAsync failed: {e}"),
                })?
                .join()
                .map_err(|e| CoreError::OcrError {
                    code: maekon_core::error_codes::ProviderCode::OcrFailed,
                    message: format!("FlushAsync get failed: {e}"),
                })?;
            writer.DetachStream().map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("DetachStream failed: {e}"),
            })?;
        }

        // Reset stream position to start
        stream.Seek(0).map_err(|e| CoreError::OcrError {
            code: maekon_core::error_codes::ProviderCode::OcrFailed,
            message: format!("Seek failed: {e}"),
        })?;

        let decoder = windows::Graphics::Imaging::BitmapDecoder::CreateAsync(&stream)
            .map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("BitmapDecoder failed: {e}"),
            })?
            .join()
            .map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("BitmapDecoder get failed: {e}"),
            })?;

        decoder
            .GetSoftwareBitmapAsync()
            .map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("GetSoftwareBitmap failed: {e}"),
            })?
            .join()
            .map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("GetSoftwareBitmap get failed: {e}"),
            })
    }

    /// Decode WebP bytes to raw RGBA via the platform-independent
    /// `super::webp_decode::decode_to_rgba` helper, then build a
    /// `SoftwareBitmap` directly from the pixel buffer — no WIC codec
    /// involved, so this works regardless of what image codecs are
    /// installed on the machine.
    ///
    /// `OcrEngine::RecognizeAsync` only accepts `Gray8`, `Nv12`, or `Bgra8`
    /// `SoftwareBitmap`s, so the decoded RGBA buffer is converted to BGRA8
    /// (byte-swap red/blue, alpha stays last) before
    /// `CreateCopyWithAlphaFromBuffer`.
    fn webp_to_software_bitmap(
        image_data: &[u8],
    ) -> Result<windows::Graphics::Imaging::SoftwareBitmap, CoreError> {
        let (width, height, pixels) = super::webp_decode::decode_to_rgba(image_data, "webp")?;
        Self::rgba_bitmap(width, height, pixels)
    }

    fn rgba_bitmap(
        width: u32,
        height: u32,
        mut pixels: Vec<u8>,
    ) -> Result<SoftwareBitmap, CoreError> {
        // RGBA -> BGRA in place: swap the R and B bytes of every pixel.
        // Alpha values come straight from the decoded image (not
        // premultiplied), so this pairs with `BitmapAlphaMode::Straight`
        // below.
        super::webp_decode::rgba_to_bgra_in_place(&mut pixels);

        let writer =
            windows::Storage::Streams::DataWriter::new().map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("DataWriter creation failed (BGRA): {e}"),
            })?;
        writer
            .WriteBytes(&pixels)
            .map_err(|e| CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: format!("WriteBytes failed (BGRA): {e}"),
            })?;
        let buffer = writer.DetachBuffer().map_err(|e| CoreError::OcrError {
            code: maekon_core::error_codes::ProviderCode::OcrFailed,
            message: format!("DetachBuffer failed (BGRA): {e}"),
        })?;

        windows::Graphics::Imaging::SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &buffer,
            windows::Graphics::Imaging::BitmapPixelFormat::Bgra8,
            width as i32,
            height as i32,
            windows::Graphics::Imaging::BitmapAlphaMode::Straight,
        )
        .map_err(|e| CoreError::OcrError {
            code: maekon_core::error_codes::ProviderCode::OcrFailed,
            message: format!("CreateCopyWithAlphaFromBuffer failed (BGRA): {e}"),
        })
    }
}

// The WinRT word/box path must never see these transformed pixels.
#[cfg(not(feature = "ocr"))]
fn context_error(error: impl std::fmt::Display) -> CoreError {
    CoreError::OcrError {
        code: maekon_core::error_codes::ProviderCode::OcrFailed,
        message: format!("Windows context OCR failed: {error}"),
    }
}

/// Only double compact groups of separated, small text-like bands. The
/// contrast test controls scaling only. Bounds retain *every* pixel that
/// differs from the corner, including faint punctuation and isolated marks.
#[cfg(not(feature = "ocr"))]
fn small_text_area(image: &image::RgbaImage, limit: u32) -> Option<(u32, u32, u32, u32)> {
    const MARGIN: u32 = 24;
    const GRID: u32 = 16;
    const MAX_SCALED_PIXELS: u64 = 2_100_000;
    let (w, h) = image.dimensions();
    if w < 7 || h < 17 {
        return None;
    }
    let stride = w as usize * 4;
    let background = &image.as_raw()[..4];
    let blank = background.repeat(w as usize);
    let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
    let (mut band_height, mut bands) = (0, 0);
    for (y, row) in image.as_raw().chunks_exact(stride).enumerate() {
        if row == blank {
            band_height = 0;
            continue;
        }
        let mut pixels = row.chunks_exact(4);
        left = left.min(pixels.clone().position(|p| p != background)? as u32);
        right = right.max(1 + pixels.rposition(|p| p != background)? as u32);
        top = top.min(y as u32);
        bottom = y as u32 + 1;
        if (right - left) * 2 > limit
            || (bottom - top) * 2 > limit
            || 4 * u64::from(right - left) * u64::from(bottom - top) > MAX_SCALED_PIXELS
        {
            return None;
        }

        // Six edges exclude solid panel borders. Reject large type, dense
        // textures and graphics instead of upsampling the entire desktop.
        let strokes = row
            .chunks_exact(4)
            .zip(row[4..].chunks_exact(4))
            .filter(|(a, b)| {
                a[0].abs_diff(b[0])
                    .max(a[1].abs_diff(b[1]))
                    .max(a[2].abs_diff(b[2]))
                    >= 24
            })
            .nth(5)
            .is_some();
        if strokes {
            band_height += 1;
            if band_height == 5 {
                bands += 1;
            }
            if band_height > 18 {
                return None;
            }
        } else {
            band_height = 0;
        }
    }
    if bands < 3 {
        return None;
    }
    // Stable padding matters for WinRT segmentation (#14552). Snap outwards
    // so a one-pixel change in the ink need not move the entire text block.
    let x = left.saturating_sub(MARGIN) / GRID * GRID;
    let y = top.saturating_sub(MARGIN) / GRID * GRID;
    let width = (right + MARGIN).next_multiple_of(GRID).min(w) - x;
    let height = (bottom + MARGIN).next_multiple_of(GRID).min(h) - y;
    (width * 2 <= limit
        && height * 2 <= limit
        && 4 * u64::from(width) * u64::from(height) <= MAX_SCALED_PIXELS)
        .then_some((x, y, width, height))
}

#[cfg(not(feature = "ocr"))]
fn context_pixels(
    frame: image::DynamicImage,
    limit: u32,
) -> Result<(u32, u32, Vec<u8>), CoreError> {
    use fast_image_resize::{
        images::Image, FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer,
    };

    let (w, h) = (frame.width(), frame.height());
    // Reject invalid inputs before conversion or the WinRT buffer copy.
    if w == 0 || h == 0 || w > limit || h > limit || u64::from(w) * u64::from(h) > 16_777_216 {
        return Err(context_error("image dimensions exceed local bounds"));
    }
    let rgba = frame.into_rgba8();
    let Some((x, y, width, height)) = small_text_area(&rgba, limit) else {
        return Ok((w, h, rgba.into_raw()));
    };
    let source =
        Image::from_vec_u8(w, h, rgba.into_raw(), PixelType::U8x4).map_err(context_error)?;
    let mut target = Image::new(width * 2, height * 2, PixelType::U8x4);
    let options = ResizeOptions::new()
        .crop(x.into(), y.into(), width.into(), height.into())
        .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear));
    Resizer::new()
        .resize(&source, &mut target, &options)
        .map_err(context_error)?;
    Ok((width * 2, height * 2, target.into_vec()))
}

#[async_trait]
impl OcrProvider for WindowsNativeOcr {
    async fn extract_elements(
        &self,
        image: &[u8],
        image_format: &str,
    ) -> Result<Vec<OcrResult>, CoreError> {
        let data = image.to_vec();
        let format = image_format.to_string();
        tokio::task::spawn_blocking(move || Self::recognize_text_blocking(&data, &format))
            .await
            .map_err(|e| CoreError::Internal {
                code: maekon_core::error_codes::InternalCode::Generic,
                message: format!("Windows OCR task join error: {e}"),
            })?
    }

    fn provider_name(&self) -> &str {
        "windows-media-ocr"
    }

    fn is_external(&self) -> bool {
        false
    }
}

#[cfg(all(test, not(feature = "ocr")))]
mod context_tests {
    use super::*;
    use image::{DynamicImage, Rgba, RgbaImage};

    fn bands(dark: bool, height: u32) -> RgbaImage {
        let value = if dark { 24 } else { 230 };
        let mut image = RgbaImage::from_pixel(160, 160, Rgba([value, value, value, 255]));
        let ink = 255 - value;
        for start in [34, 66, 98] {
            for y in start..start + height {
                for x in [50, 54, 58, 62] {
                    image.put_pixel(x, y, Rgba([ink, ink, ink, 255]));
                }
            }
        }
        image
    }

    #[test]
    fn small_bands_gain_pixels_without_losing_a_faint_outlier() {
        for dark in [false, true] {
            let mut image = bands(dark, 10);
            let mut mark = *image.get_pixel(0, 0);
            mark[2] ^= 1;
            image.put_pixel(159, 1, mark);
            assert_eq!(small_text_area(&image, 512), Some((16, 0, 144, 144)));
            let (w, h, bytes) = context_pixels(DynamicImage::ImageRgba8(image), 512).unwrap();
            assert_eq!((w, h, bytes.len()), (288, 288, 288 * 288 * 4));
        }
    }

    #[test]
    fn padding_is_stable_and_never_rounds_an_odd_edge_inward() {
        let mut image = bands(false, 10);
        let ink = *image.get_pixel(50, 34);
        let bounds = small_text_area(&image, 512);
        assert_eq!(bounds, Some((16, 0, 80, 144)));
        image.put_pixel(49, 33, ink);
        assert_eq!(small_text_area(&image, 512), bounds);
        let mut odd = image::imageops::crop_imm(&image, 0, 0, 159, 157).to_image();
        odd.put_pixel(158, 156, ink);
        assert_eq!(small_text_area(&odd, 512), Some((16, 0, 143, 157)));
        assert!(small_text_area(&odd, 313).is_none());
    }

    #[test]
    fn preserve_original_input_for_large_type_blank_texture_and_limited_space() {
        let mut texture = bands(true, 10);
        for y in 0..texture.height() {
            for x in (0..texture.width()).step_by(2) {
                texture.put_pixel(x, y, Rgba([255; 4]));
            }
        }
        for (image, limit) in [
            (bands(false, 24), 512),
            (RgbaImage::new(160, 160), 512),
            (texture, 512),
            (bands(false, 10), 160),
            (RgbaImage::new(1, 5), 100),
        ] {
            let expected = (image.width(), image.height(), image.as_raw().clone());
            let result = context_pixels(DynamicImage::ImageRgba8(image), limit).unwrap();
            assert_eq!(result, expected);
        }
        for (width, height) in [(0, 9), (9, 0), (101, 9), (9, 101)] {
            let image = DynamicImage::new_rgba8(width, height);
            assert!(matches!(
                context_pixels(image, 100).unwrap_err(),
                CoreError::OcrError {
                    code: maekon_core::error_codes::ProviderCode::OcrFailed,
                    message,
                } if message == "Windows context OCR failed: image dimensions exceed local bounds"
            ));
        }
    }

    #[test]
    fn scattered_small_rows_cannot_exceed_the_pixel_budget() {
        let mut image = RgbaImage::from_pixel(900, 900, Rgba([24, 24, 24, 255]));
        image::imageops::replace(&mut image, &bands(true, 10), 0, 0);
        assert!(small_text_area(&image, 4096).is_some());
        image.put_pixel(899, 899, Rgba([1; 4]));
        assert!(small_text_area(&image, 4096).is_none());
    }
}
