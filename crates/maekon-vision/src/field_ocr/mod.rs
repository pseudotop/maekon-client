//! Optional, local-only OCR for one authorized field. No capture, model
//! installation, automatic action or network fallback.

mod route;
#[cfg(test)]
mod tests;
mod verify;

pub use route::{review, Device, Engine, Review, Script};
pub use verify::{Provenance, Source};

use image::{codecs::png::PngEncoder, imageops, ExtendedColorType, GrayImage, ImageEncoder};
use maekon_core::{
    error::CoreError,
    ports::vision::{CaptureAccess, CapturePermit},
};
use std::{sync::Arc, time::Duration};
use tokio::{
    sync::{oneshot, Semaphore},
    time::{timeout_at, Instant},
};
use zeroize::{Zeroize, Zeroizing};

/// Opaque observation generations and target identifiers. A reused PID or
/// window handle alone is insufficient to identify a process or frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldKey {
    pub session: u64,
    pub process: u64,
    pub window: u64,
    pub frame: u64,
    pub row: u64,
    pub control: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Korean,
    English,
    Code,
    Digits,
    Identifier,
    Amount,
    Mixed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Original,
    /// The application rendered new pixels at a larger scale.
    Repainted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sampling {
    Original,
    Enlarged,
    Repainted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    Limit,
    TooSmall,
    Unsupported,
    Busy,
    Deadline,
    Denied,
    Stale,
    Failed,
    Empty,
    Ambiguous,
    Mismatch,
}

pub type CurrentField = Arc<dyn Fn() -> Option<FieldKey> + Send + Sync>;

/// A single crop with the permit that accompanied the original pixels.
/// The observer must independently re-resolve the live field.
pub struct Field {
    pub key: FieldKey,
    pub kind: Kind,
    pub pixels: GrayImage,
    pub glyph_px: u32,
    pub origin: Origin,
    pub permit: CapturePermit,
    pub current: CurrentField,
}

struct Authority {
    key: FieldKey,
    permit: CapturePermit,
    current: CurrentField,
}

impl Authority {
    fn check(&self) -> Result<(), Hold> {
        for access in [
            CaptureAccess::Ocr,
            CaptureAccess::FullText,
            CaptureAccess::CurrentScene,
        ] {
            self.permit.check(access).map_err(|_| Hold::Denied)?;
        }
        if (self.current)() != Some(self.key) {
            return Err(Hold::Stale);
        }
        self.permit
            .check(CaptureAccess::Retain)
            .map_err(|_| Hold::Denied)
    }
}

/// Candidate text stays private. Only a fresh comparison can consume it.
pub struct Reading {
    authority: Authority,
    text: Zeroizing<String>,
    pub sampling: Sampling,
    pub attempts: usize,
    pub device: Device,
}

// Taking either an owned image or a borrowed plane lets the caller verify
// erasure while it still owns the backing storage.
struct Pixels<T: std::ops::DerefMut<Target = [u8]> = GrayImage>(T);

impl<T: std::ops::DerefMut<Target = [u8]>> Drop for Pixels<T> {
    fn drop(&mut self) {
        self.0.deref_mut().zeroize();
    }
}

struct Crop {
    png: Zeroizing<Vec<u8>>,
    size: (u32, u32),
    sampling: Sampling,
}

fn encode(mut input: Pixels, glyph: u32, origin: Origin) -> Result<Crop, Hold> {
    let (w, h) = input.0.dimensions();
    if !(6..=h).contains(&glyph) || w < 3 {
        return Err(Hold::TooSmall);
    }
    if w > 2048 || h > 256 {
        return Err(Hold::Limit);
    }
    let sampling = match origin {
        Origin::Repainted => Sampling::Repainted,
        Origin::Original if glyph < 12 => {
            if w > 1024 || h > 128 {
                return Err(Hold::Limit);
            }
            input = Pixels(imageops::resize(
                &input.0,
                w * 2,
                h * 2,
                imageops::FilterType::Triangle,
            ));
            Sampling::Enlarged
        }
        Origin::Original => Sampling::Original,
    };
    let size = input.0.dimensions();
    let mut png = Zeroizing::new(Vec::new());
    PngEncoder::new(&mut *png)
        .write_image(input.0.as_raw(), size.0, size.1, ExtendedColorType::L8)
        .map_err(|_| Hold::Failed)?;
    Ok(Crop {
        png,
        size,
        sampling,
    })
}

/// Share one reader per worker pool. A non-interruptible backend retains
/// its slot until it exits, even when the caller timed out or went away.
pub struct Reader {
    slot: Arc<Semaphore>,
}

impl Default for Reader {
    fn default() -> Self {
        Self {
            slot: Arc::new(Semaphore::new(1)),
        }
    }
}

impl Reader {
    /// The total budget also covers queueing, live observation and encoding.
    pub async fn read(
        &self,
        field: Field,
        inventory: Vec<Engine>,
        budget: Duration,
    ) -> Result<Reading, Hold> {
        let input = Pixels(field.pixels);
        let deadline = Instant::now().checked_add(budget).ok_or(Hold::Limit)?;
        let slot = self
            .slot
            .clone()
            .try_acquire_owned()
            .map_err(|_| Hold::Busy)?;
        let authority = Authority {
            key: field.key,
            permit: field.permit,
            current: field.current,
        };
        let (tx, rx) = oneshot::channel();
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || {
            let result = runtime.block_on(async {
                let active = || {
                    if tx.is_closed() || Instant::now() >= deadline {
                        return Err(Hold::Deadline);
                    }
                    Ok(())
                };
                let check = || {
                    active()?;
                    authority.check()?;
                    active()
                };
                check()?;
                let plan = route::order(inventory, field.kind)?;
                let crop = encode(input, field.glyph_px, field.origin)?;
                let mut last = Hold::Empty;
                for (index, engine) in plan.into_iter().enumerate() {
                    check()?;
                    let device = engine.device.ok_or(Hold::Unsupported)?;
                    if !engine.in_process() {
                        return Err(Hold::Denied);
                    }
                    if engine.cost() >= deadline.saturating_duration_since(Instant::now()) {
                        return Err(Hold::Deadline);
                    }
                    active()?;
                    let result = engine
                        .provider
                        .extract_elements(&crop.png, "png")
                        .await
                        .map(verify::Words);
                    check()?;
                    let words = match result {
                        Ok(words) => words,
                        Err(CoreError::OcrError { .. }) => {
                            last = Hold::Failed;
                            continue;
                        }
                        Err(_) => return Err(Hold::Denied),
                    };
                    match words.parse(field.kind, crop.size) {
                        Ok(text) => {
                            return Ok(Reading {
                                authority,
                                text,
                                sampling: crop.sampling,
                                attempts: index + 1,
                                device,
                            })
                        }
                        Err(Hold::Empty) => last = Hold::Empty,
                        Err(reason) => return Err(reason),
                    }
                }
                Err(last)
            });
            drop(slot);
            let _ = tx.send(result);
        });
        let result = timeout_at(deadline, rx)
            .await
            .map_err(|_| Hold::Deadline)?
            .map_err(|_| Hold::Failed)?;
        if Instant::now() >= deadline {
            return Err(Hold::Deadline);
        }
        result
    }
}
