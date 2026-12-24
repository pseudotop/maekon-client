//! A stored picture must not show text that nobody read and covered (#14609).
use super::*;
use maekon_core::ports::ocr_provider::{OcrProvider, OcrResult};

/// What a customer screen may show: a phone number, an e-mail address, a card number, an API key.
const LINES: [&str; 4] = [
    "010-4821-7395",
    "kim@example.com",
    "4929 1853 7702 6418",
    "sk-live-9482017365",
];
/// Every letter has 5 x 7 dots of 4 x 4 pixels.
const DOT: u32 = 4;
const PITCH: u32 = 6 * DOT;
const LEFT: u32 = 72;
const SCREEN: (u32, u32) = (960, 540);

/// Rows of the letters, highest bit on the left.
const FONT: [(char, [u8; 7]); 25] = [
    ('0', [14, 17, 19, 21, 25, 17, 14]),
    ('1', [4, 12, 4, 4, 4, 4, 14]),
    ('2', [14, 17, 1, 2, 4, 8, 31]),
    ('3', [31, 2, 4, 2, 1, 17, 14]),
    ('4', [2, 6, 10, 18, 31, 2, 2]),
    ('5', [31, 16, 30, 1, 1, 17, 14]),
    ('6', [6, 8, 16, 30, 17, 17, 14]),
    ('7', [31, 1, 2, 4, 8, 8, 8]),
    ('8', [14, 17, 17, 14, 17, 17, 14]),
    ('9', [14, 17, 17, 15, 1, 2, 12]),
    ('-', [0, 0, 0, 31, 0, 0, 0]),
    ('.', [0, 0, 0, 0, 0, 12, 12]),
    ('@', [14, 17, 1, 13, 21, 21, 14]),
    ('a', [0, 0, 14, 1, 15, 17, 15]),
    ('c', [0, 0, 14, 16, 16, 17, 14]),
    ('e', [0, 0, 14, 17, 31, 16, 14]),
    ('i', [4, 0, 12, 4, 4, 4, 14]),
    ('k', [16, 16, 18, 20, 24, 20, 18]),
    ('l', [12, 4, 4, 4, 4, 4, 14]),
    ('m', [0, 0, 26, 21, 21, 17, 17]),
    ('o', [0, 0, 14, 17, 17, 17, 14]),
    ('p', [0, 0, 30, 17, 30, 16, 16]),
    ('s', [0, 0, 14, 16, 14, 1, 30]),
    ('v', [0, 0, 17, 17, 17, 10, 4]),
    ('x', [0, 0, 17, 10, 4, 10, 17]),
];

fn dots(rows: &[u8; 7]) -> impl Iterator<Item = (u32, u32, bool)> + '_ {
    (0..7u32).flat_map(move |y| (0..5u32).map(move |x| (x, y, rows[y as usize] & (16 >> x) != 0)))
}

fn top(line: usize) -> u32 {
    60 + 110 * line as u32
}

/// Letters of all lines with the place of their left upper corner.
fn letters() -> impl Iterator<Item = (char, u32, u32)> {
    LINES.iter().enumerate().flat_map(|(line, text)| {
        text.chars()
            .enumerate()
            .filter(|(_, letter)| *letter != ' ')
            .map(move |(n, letter)| (letter, LEFT + PITCH * n as u32, top(line)))
    })
}

fn customer_screen() -> DynamicImage {
    let mut screen =
        image::RgbaImage::from_pixel(SCREEN.0, SCREEN.1, image::Rgba([255, 255, 255, 255]));
    for (letter, left, top) in letters() {
        let (_, rows) = FONT.iter().find(|(known, _)| *known == letter).unwrap();
        for (x, y, _) in dots(rows).filter(|(_, _, ink)| *ink) {
            for (dx, dy) in (0..DOT).flat_map(|dx| (0..DOT).map(move |dy| (dx, dy))) {
                screen.put_pixel(
                    left + x * DOT + dx,
                    top + y * DOT + dy,
                    image::Rgba([20, 20, 20, 255]),
                );
            }
        }
    }
    DynamicImage::ImageRgba8(screen)
}

/// Share of the letters that a reader gets right who knows the font and the place of every letter.
fn legible(webp: &[u8]) -> f32 {
    let stored = image::load_from_memory_with_format(webp, image::ImageFormat::WebP)
        .unwrap()
        .to_luma8();
    let brightness = |x: u32, y: u32| {
        // Middle of the dot, blended from the four stored pixels around it.
        let at = |place: u32, stored: u32, screen: u32| {
            ((place as f32 + DOT as f32 / 2.0) * stored as f32 / screen as f32 - 0.5)
                .clamp(0.0, (stored - 1) as f32)
        };
        let (x, y) = (
            at(x, stored.width(), SCREEN.0),
            at(y, stored.height(), SCREEN.1),
        );
        let pixel = |x: f32, y: f32| f32::from(stored.get_pixel(x as u32, y as u32).0[0]);
        let (left, upper) = (x.floor(), y.floor());
        let row = |y: f32| pixel(left, y) * (1.0 - (x - left)) + pixel(x.ceil(), y) * (x - left);
        row(upper) * (1.0 - (y - upper)) + row(y.ceil()) * (y - upper)
    };
    let right = letters()
        .filter(|(letter, left, top)| {
            let similarity = |rows: &[u8; 7]| {
                let pairs: Vec<(f32, f32)> = dots(rows)
                    .map(|(x, y, ink)| {
                        let seen = 255.0 - brightness(left + x * DOT, top + y * DOT);
                        (seen, f32::from(u8::from(ink)))
                    })
                    .collect();
                let mean = |pick: fn(&(f32, f32)) -> f32| {
                    pairs.iter().map(pick).sum::<f32>() / pairs.len() as f32
                };
                let (seen, ink) = (mean(|p| p.0), mean(|p| p.1));
                let sum = |value: &dyn Fn(&(f32, f32)) -> f32| pairs.iter().map(value).sum::<f32>();
                let spread = sum(&|p| (p.0 - seen).powi(2)) * sum(&|p| (p.1 - ink).powi(2));
                sum(&|p| (p.0 - seen) * (p.1 - ink)) / spread.sqrt().max(f32::EPSILON)
            };
            let best = FONT
                .iter()
                .max_by(|a, b| similarity(&a.1).total_cmp(&similarity(&b.1)))
                .unwrap();
            best.0 == *letter
        })
        .count();
    right as f32 / letters().count() as f32
}

struct Screen;

impl CaptureSource for Screen {
    fn capture(
        &self,
        _bounds: Option<&WindowBounds>,
        permit: &CapturePermit,
    ) -> Result<(DynamicImage, Option<usize>), CoreError> {
        let pixels =
            crate::capture::capture_pixels_authorized(37, permit, &mut || Ok(customer_screen()))?;
        Ok((pixels, Some(0)))
    }
}

/// Reads all lines, or fails.
struct Reader {
    works: bool,
}

#[async_trait]
impl OcrProvider for Reader {
    async fn extract_elements(&self, _: &[u8], _: &str) -> Result<Vec<OcrResult>, CoreError> {
        if !self.works {
            return Err(CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: "synthetic reader failure".into(),
            });
        }
        Ok(LINES
            .iter()
            .enumerate()
            .map(|(line, text)| OcrResult {
                text: (*text).into(),
                x: LEFT as i32,
                y: top(line) as i32,
                width: text.len() as u32 * PITCH,
                height: 7 * DOT,
                confidence: 0.99,
            })
            .collect())
    }
    fn provider_name(&self) -> &str {
        "synthetic-reader"
    }
    fn is_external(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Text {
    Read,
    NoConsent,
    NoReader,
    ReaderFails,
}

fn setup(level: PiiFilterLevel, text: Text) -> (EdgeFrameProcessor, CapturePermit) {
    let mut config = AppConfig::default_config();
    config.privacy.pii_filter_level = level;
    let fixture = ProcessorAuthorityFixture::with_config(false, config);
    fixture
        .ocr_allowed
        .store(text != Text::NoConsent, Ordering::SeqCst);
    let reader: Option<Arc<dyn OcrProvider>> = match text {
        Text::NoReader => None,
        _ => Some(Arc::new(Reader {
            works: text != Text::ReaderFails,
        })),
    };
    let processor = EdgeFrameProcessor::new(480, 270, None)
        .with_capture_source(Arc::new(Screen))
        .with_ocr_provider(reader);
    (processor, fixture.authority.authorize(None).unwrap())
}

async fn capture(level: PiiFilterLevel, text: Text, importance: f32) -> ProcessedFrame {
    let (processor, permit) = setup(level, text);
    let mut request = guarded_request(importance);
    request.ocr_processing_permitted = text != Text::NoConsent;
    processor
        .capture_authorized(&request, &permit)
        .await
        .unwrap()
}

fn stored(frame: &ProcessedFrame) -> (Vec<u8>, Option<(u32, u32)>) {
    let (data, size) = match frame.image_payload.as_ref().unwrap() {
        ImagePayload::Full { data, .. } => (data, None),
        ImagePayload::Thumbnail {
            data,
            width,
            height,
        } => (data, Some((*width, *height))),
        other => panic!("unexpected payload {other:?}"),
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data)
        .unwrap();
    (bytes, size)
}

const IMPORTANCES: [f32; 4] = [0.3, 0.5, 0.7, 0.9];
const TEXTS: [Text; 4] = [
    Text::Read,
    Text::NoConsent,
    Text::NoReader,
    Text::ReaderFails,
];

#[tokio::test]
async fn stored_screens_show_no_text_that_was_not_read_and_covered() {
    for importance in IMPORTANCES {
        for text in TEXTS {
            let (picture, size) =
                stored(&capture(PiiFilterLevel::Standard, text, importance).await);
            let read = importance >= 0.8 && text == Text::Read;
            assert_eq!(size, (!read).then_some((39, 22)), "{importance} {text:?}");
            let share = legible(&picture);
            assert!(share < 0.25, "{importance} {text:?}: {share} is legible");

            // The same screen with the filter off is legible, so the reader above can read.
            let (picture, _) = stored(&capture(PiiFilterLevel::Off, text, importance).await);
            let share = legible(&picture);
            assert!(
                share > 0.95,
                "{importance} {text:?}: only {share} is legible"
            );
            if importance >= 0.8 {
                let best = encoder::encode_webp(&customer_screen(), WebPQuality::High).unwrap();
                assert!(picture == best, "{text:?}: stored at a lower quality");
            }
        }
    }
}

/// The pictures from just before and after an event are saved as they are.
#[tokio::test]
async fn previews_show_no_text_either() {
    for (level, expected) in [
        (PiiFilterLevel::Standard, 0.0..0.25),
        (PiiFilterLevel::Off, 0.95..1.1),
    ] {
        for text in TEXTS {
            let (processor, permit) = setup(level, text);
            let read_text = text != Text::NoConsent;
            let preview = processor
                .preview_authorized(None, &permit, read_text)
                .await
                .unwrap();
            // Not the frame that was kept for the preview.
            processor.clear_transient_reuse();
            let after = processor.thumbnail_authorized(None, &permit).await.unwrap();
            for picture in [preview.thumbnail, after] {
                let share = legible(&picture);
                assert!(expected.contains(&share), "{level:?} {text:?}: {share}");
            }
        }
    }
}
