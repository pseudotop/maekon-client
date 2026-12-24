//! Reproducible synthetic capture-reuse baseline benchmark for issue #12021 (MK-CAP-04).
//!
//! Measures synthetic source workloads (NOT an installed app or live OS display capture).
//! Compares `baseline` (separate grabs for preview and trigger/post + base64 thumbnail round-trip)
//! against `optimized` (single-permit frame reuse + direct WebP thumbnail encoding).
//!
//! Usage:
//!   cargo run -p maekon-vision --example capture_reuse_baseline
//!   cargo run -p maekon-vision --example capture_reuse_baseline -- --json-out path.json

#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
use async_trait::async_trait;
use base64::Engine as _;
use chrono::Utc;
use image::{DynamicImage, Rgba, RgbaImage};
use maekon_core::config::{AppConfig, PiiFilterLevel};
use maekon_core::error::CoreError;
use maekon_core::models::context::{WindowBounds, WindowInfo};
use maekon_core::models::frame::ImagePayload;
#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
use maekon_core::ports::ocr_provider::{OcrProvider, OcrResult};
use maekon_core::ports::vision::{
    capture_denied, CaptureAccess, CaptureAuthority, CaptureGuard, CapturePermit, CaptureRequest,
    FrameProcessor,
};
use maekon_vision::capture::{capture_pixels_authorized, CaptureSource};
use maekon_vision::encoder::{self, WebPQuality};
use maekon_vision::processor::EdgeFrameProcessor;
use maekon_vision::ring_buffer::{CaptureRingBuffer, RingFrame};
use maekon_vision::thumbnail;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const BENCH_SEED: u64 = 0x1202_1202_6122_2001;
const COLD_RUNS: usize = 1;
const WARM_RUNS: usize = 5;
const STABILITY_TICKS: usize = 2_000;
const THUMB_W: u32 = 160;
const THUMB_H: u32 = 90;
const DISPLAY_ID: u32 = 101;

fn next_u64(state: &mut u64) -> u64 {
    let mut x = if *state == 0 { 1 } else { *state };
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    *state = x;
    x
}

fn make_synthetic_frame(width: u32, height: u32, mut seed: u64) -> DynamicImage {
    let mut c = || (next_u64(&mut seed) % 180 + 30) as u8;
    let bg = [c(), c(), c()];
    let mut img = RgbaImage::from_pixel(width, height, Rgba([bg[0], bg[1], bg[2], 255]));
    let ink = Rgba([255 - bg[0], 255 - bg[1], 255 - bg[2], 255]);
    for band in 0..(height / 24).clamp(2, 16) {
        let y0 = (band * 20 + 6).min(height.saturating_sub(4));
        let x0 = ((next_u64(&mut seed) as u32) % (width / 4).max(1)).min(width.saturating_sub(2));
        let len = ((next_u64(&mut seed) as u32) % (width / 2).max(1) + 8).min(width - x0);
        for y in y0..(y0 + 3).min(height) {
            for x in (x0..(x0 + len)).step_by(2) {
                img.put_pixel(x, y, ink);
            }
        }
    }
    DynamicImage::ImageRgba8(img)
}

struct SyntheticSource {
    frames: Vec<DynamicImage>,
    cursor: AtomicUsize,
    grabs: Arc<AtomicUsize>,
}

impl CaptureSource for SyntheticSource {
    fn capture(
        &self,
        bounds: Option<&WindowBounds>,
        permit: &CapturePermit,
    ) -> Result<(DynamicImage, Option<usize>), CoreError> {
        let monitor_id = bounds.map_or(Some(0), |b| Some(usize::from(b.x >= 1920)));
        let pixels = capture_pixels_authorized(DISPLAY_ID, permit, &mut || {
            self.grabs.fetch_add(1, Ordering::SeqCst);
            let idx = self.cursor.load(Ordering::SeqCst);
            Ok(self
                .frames
                .get(idx % self.frames.len().max(1))
                .cloned()
                .unwrap_or_else(|| DynamicImage::new_rgba8(64, 36)))
        })?;
        Ok((pixels, monitor_id))
    }
}

struct BenchState {
    live_epoch: AtomicU64,
    scene_allowed: AtomicBool,
    ocr_allowed: AtomicBool,
    snapshot: Arc<AppConfig>,
}

struct BenchGuard {
    bound_epoch: u64,
    state: Arc<BenchState>,
}

impl CaptureGuard for BenchGuard {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        if self.state.live_epoch.load(Ordering::SeqCst) != self.bound_epoch {
            return Err(capture_denied("benchmark grant revoked"));
        }
        let scene_ok = self.state.scene_allowed.load(Ordering::SeqCst);
        match access {
            CaptureAccess::Acquire { display_id } if display_id != DISPLAY_ID => {
                Err(capture_denied("benchmark display mismatch"))
            }
            CaptureAccess::CurrentScene | CaptureAccess::Acquire { .. } if !scene_ok => {
                Err(capture_denied("benchmark scene changed"))
            }
            CaptureAccess::Ocr | CaptureAccess::FullText
                if !self.state.ocr_allowed.load(Ordering::SeqCst) =>
            {
                Err(capture_denied("benchmark ocr consent withheld"))
            }
            _ => Ok(()),
        }
    }

    fn display_id(&self) -> Option<u32> {
        Some(DISPLAY_ID)
    }

    fn config_snapshot(&self) -> Option<Arc<AppConfig>> {
        Some(self.state.snapshot.clone())
    }
}

struct BenchAuthority(Arc<BenchState>);

impl BenchAuthority {
    fn new(ocr_enabled: bool) -> Self {
        let mut config = AppConfig::default_config();
        config.privacy.pii_filter_level = PiiFilterLevel::Standard;
        config.vision.ocr_enabled = ocr_enabled;
        config.vision.thumbnail_width = THUMB_W;
        config.vision.thumbnail_height = THUMB_H;
        Self(Arc::new(BenchState {
            live_epoch: AtomicU64::new(1),
            scene_allowed: AtomicBool::new(true),
            ocr_allowed: AtomicBool::new(ocr_enabled),
            snapshot: Arc::new(config),
        }))
    }
}

impl CaptureAuthority for BenchAuthority {
    fn authorize(&self, _expected: Option<&WindowInfo>) -> Result<CapturePermit, CoreError> {
        Ok(CapturePermit::new(Arc::new(BenchGuard {
            bound_epoch: self.0.live_epoch.load(Ordering::SeqCst),
            state: self.0.clone(),
        })))
    }
}

#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
struct SyntheticOcr {
    invocations: Arc<AtomicUsize>,
    delay: Duration,
    fail_every: usize,
    bilingual: bool,
}

#[cfg(all(feature = "native-vision", not(feature = "ocr")))]
#[async_trait]
impl OcrProvider for SyntheticOcr {
    async fn extract_elements(
        &self,
        _image: &[u8],
        _format: &str,
    ) -> Result<Vec<OcrResult>, CoreError> {
        let n = self.invocations.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
        if self.fail_every > 0 && n.is_multiple_of(self.fail_every) {
            return Err(CoreError::OcrError {
                code: maekon_core::error_codes::ProviderCode::OcrFailed,
                message: "synthetic ocr timeout or failure".to_string(),
            });
        }
        // Uses Unicode escapes for Korean tokens so this source stays 100% ASCII.
        let text = if self.bilingual {
            "\u{C6D0}\u{C2EC} Invoice #2026 contact ops@example.test \u{AC80}\u{C99D}".to_string()
        } else {
            "Editor session summary line 42".to_string()
        };
        Ok(vec![OcrResult {
            text,
            x: 16,
            y: 12,
            width: 240,
            height: 24,
            confidence: 0.96,
        }])
    }

    fn provider_name(&self) -> &str {
        "synthetic-local-ocr"
    }

    fn is_external(&self) -> bool {
        false
    }
}

#[derive(Clone, Copy)]
enum FollowUp {
    None,
    Capture(f32, Option<WindowBounds>, f64, bool),
    PostThumbnail(Option<WindowBounds>),
}

#[derive(Clone, Copy)]
struct TickPlan {
    skipped_idle: bool,
    frame_idx: usize,
    preview_bounds: Option<WindowBounds>,
    context_ocr: bool,
    revoke_after_preview: bool,
    follow_up: FollowUp,
}

#[derive(Default)]
struct RunSample {
    actual_grabs: usize,
    ocr_invocations: usize,
    encode_bytes: usize,
    max_retained_slots: usize,
    revoked_blocked: usize,
    tick_us: Vec<u64>,
    preview_us: Vec<u64>,
    follow_up_us: Vec<u64>,
    ocr_us: Vec<u64>,
    legacy_thumb_us: Vec<u64>,
}

#[derive(Debug, Serialize)]
struct StageLatencyUs {
    p50_us: u64,
    p95_us: u64,
}

#[derive(Debug, Serialize)]
struct ModeMetrics {
    runs_included: usize,
    actual_grabs_per_run: usize,
    ocr_invocations_per_run: usize,
    encode_bytes_per_run: usize,
    retained_slots_after_tick: usize,
    revoked_reuse_attempts_blocked_per_run: usize,
    tick_total: StageLatencyUs,
    preview: StageLatencyUs,
    follow_up: StageLatencyUs,
    ocr: StageLatencyUs,
    legacy_thumb_encode: StageLatencyUs,
}

#[derive(Debug, Serialize)]
struct ScenarioDelta {
    grabs_saved_per_run: i64,
    grab_reduction_pct: f64,
    tick_p50_delta_us: i64,
    tick_p95_delta_us: i64,
    legacy_thumb_p50_delta_us: i64,
}

#[derive(Debug, Serialize)]
struct ScenarioReport {
    scenario: String,
    resolution: String,
    ticks: usize,
    cold_baseline: ModeMetrics,
    cold_optimized: ModeMetrics,
    warm_baseline: ModeMetrics,
    warm_optimized: ModeMetrics,
    warm_delta: ScenarioDelta,
}

#[derive(Debug, Serialize)]
struct StabilityReport {
    ticks: usize,
    resolution: String,
    actual_grabs: usize,
    max_retained_slots_after_tick: usize,
    revoked_reuse_attempts_blocked: usize,
    first_200_tick_p95_us: u64,
    last_200_tick_p95_us: u64,
}

#[derive(Debug, Serialize)]
struct ManifestReport {
    schema_version: u32,
    issue: u32,
    measurement_kind: &'static str,
    installed_app_30m_soak_executed: bool,
    unexecuted_scope: Vec<&'static str>,
    os: &'static str,
    arch: &'static str,
    build_profile: &'static str,
    features: Vec<&'static str>,
    seed: u64,
    cold_runs: usize,
    warm_runs: usize,
    scenarios: Vec<ScenarioReport>,
    long_running_stability: StabilityReport,
}

fn percentile_us(values: &[u64], pct: usize) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[((sorted.len() - 1) * pct) / 100]
}

fn aggregate_runs(samples: &[RunSample]) -> ModeMetrics {
    let n = samples.len().max(1);
    let avg = |f: fn(&RunSample) -> usize| samples.iter().map(f).sum::<usize>() / n;
    let stage = |f: fn(&RunSample) -> &[u64]| {
        let all: Vec<u64> = samples.iter().flat_map(|s| f(s).iter().copied()).collect();
        StageLatencyUs {
            p50_us: percentile_us(&all, 50),
            p95_us: percentile_us(&all, 95),
        }
    };
    ModeMetrics {
        runs_included: samples.len(),
        actual_grabs_per_run: avg(|s| s.actual_grabs),
        ocr_invocations_per_run: avg(|s| s.ocr_invocations),
        encode_bytes_per_run: avg(|s| s.encode_bytes),
        retained_slots_after_tick: samples
            .iter()
            .map(|s| s.max_retained_slots)
            .max()
            .unwrap_or(0),
        revoked_reuse_attempts_blocked_per_run: avg(|s| s.revoked_blocked),
        tick_total: stage(|s| &s.tick_us),
        preview: stage(|s| &s.preview_us),
        follow_up: stage(|s| &s.follow_up_us),
        ocr: stage(|s| &s.ocr_us),
        legacy_thumb_encode: stage(|s| &s.legacy_thumb_us),
    }
}

fn payload_bytes(payload: &Option<ImagePayload>) -> usize {
    match payload {
        Some(ImagePayload::Full { data, .. })
        | Some(ImagePayload::Delta { data, .. })
        | Some(ImagePayload::Thumbnail { data, .. }) => data.len(),
        None => 0,
    }
}

fn measure_legacy_thumb_encode(frame: &DynamicImage, optimized: bool) -> Result<u64, CoreError> {
    let start = Instant::now();
    let thumb = thumbnail::resize_to_fit(frame, THUMB_W, THUMB_H)?;
    let _bytes = if optimized {
        encoder::encode_webp(&thumb, WebPQuality::Low)?
    } else {
        let b64 = encoder::encode_webp_base64(&thumb, WebPQuality::Low)?;
        base64::engine::general_purpose::STANDARD
            .decode(&b64)
            .map_err(|e| CoreError::Internal {
                code: maekon_core::error_codes::InternalCode::Generic,
                message: format!("baseline base64 decode failed: {e}"),
            })?
    };
    Ok(start.elapsed().as_micros() as u64)
}

struct PlanRunConfig {
    optimized_reuse: bool,
    ocr: Option<(Duration, usize, bool)>,
    measure_legacy_thumb: bool,
    thumb_dims: (u32, u32),
}

async fn execute_plan(
    plans: &[TickPlan],
    frames: &[DynamicImage],
    cfg: &PlanRunConfig,
) -> Result<RunSample, CoreError> {
    let grabs = Arc::new(AtomicUsize::new(0));
    let ocr_invocations = Arc::new(AtomicUsize::new(0));
    let source = Arc::new(SyntheticSource {
        frames: frames.to_vec(),
        cursor: AtomicUsize::new(0),
        grabs: grabs.clone(),
    });
    let authority = Arc::new(BenchAuthority::new(cfg.ocr.is_some()));

    let processor = EdgeFrameProcessor::new(cfg.thumb_dims.0, cfg.thumb_dims.1, None)
        .with_capture_source(source.clone())
        .with_capture_authority(authority.clone());
    #[cfg(all(feature = "native-vision", not(feature = "ocr")))]
    let processor = processor.with_ocr_provider(cfg.ocr.map(|(delay, fail_every, bilingual)| {
        Arc::new(SyntheticOcr {
            invocations: ocr_invocations.clone(),
            delay,
            fail_every,
            bilingual,
        }) as Arc<dyn OcrProvider>
    }));

    let mut sample = RunSample::default();
    let mut last_sig: Option<Vec<u64>> = None;
    // Mirror production permit retention in CaptureRingBuffer, ContextOcr,
    // AuthorizedFrameStorage.latest, and monitor pixel_origin across ticks.
    let ring_buffer = CaptureRingBuffer::new(6, 2, 0.5);
    let mut context_ocr_previous: Option<(Vec<u64>, CapturePermit)> = None;
    let mut storage_latest: Option<CapturePermit> = None;
    let mut pixel_origin: Option<CapturePermit> = None;

    for plan in plans {
        let tick_start = Instant::now();
        if plan.skipped_idle {
            sample.tick_us.push(tick_start.elapsed().as_micros() as u64);
            sample.max_retained_slots = sample
                .max_retained_slots
                .max(processor.retained_reuse_slot_count());
            continue;
        }
        source.cursor.store(plan.frame_idx, Ordering::SeqCst);
        authority.0.scene_allowed.store(true, Ordering::SeqCst);

        let origin = processor.begin_capture(None)?;
        let prev_start = Instant::now();
        let preview = processor
            .preview_authorized(plan.preview_bounds.as_ref(), &origin, plan.context_ocr)
            .await?;
        sample
            .preview_us
            .push(prev_start.elapsed().as_micros() as u64);
        sample.encode_bytes += preview.thumbnail.len();
        ring_buffer.push_authorized(
            RingFrame {
                timestamp: Utc::now(),
                thumbnail_data: preview.thumbnail,
                app_name: "SyntheticApp".to_string(),
                window_title: "SyntheticDocument".to_string(),
                accessibility_elements: Vec::new(),
            },
            origin.clone(),
        )?;

        if cfg.measure_legacy_thumb {
            if let Some(frame) = frames.get(plan.frame_idx % frames.len().max(1)) {
                sample
                    .legacy_thumb_us
                    .push(measure_legacy_thumb_encode(frame, cfg.optimized_reuse)?);
            }
        }
        if let Some(ctx_sample) = preview.sample {
            context_ocr_previous = Some((ctx_sample.signature.clone(), origin.clone()));
            if last_sig.as_ref() != Some(&ctx_sample.signature) {
                last_sig = Some(ctx_sample.signature);
                let ocr_start = Instant::now();
                let _ = ctx_sample.reader.await;
                sample.ocr_us.push(ocr_start.elapsed().as_micros() as u64);
            }
        }
        // Mirror flush_pre_event writing an authorized ring entry into storage_latest
        // before a possible pause/revoke veto blocks handle_frame_capture.
        if matches!(plan.follow_up, FollowUp::Capture(imp, ..) if imp >= 0.5) {
            storage_latest = Some(origin.clone());
        }
        if plan.revoke_after_preview {
            authority.0.live_epoch.fetch_add(1, Ordering::SeqCst);
        }

        let separate_permit = if cfg.optimized_reuse || plan.revoke_after_preview {
            None
        } else {
            // Reproduces pre-#12021 separate-grab behavior without altering production logic.
            Some(processor.begin_capture(None)?)
        };
        let follow_permit = separate_permit.as_ref().unwrap_or(&origin);
        let follow_start = Instant::now();
        match plan.follow_up {
            FollowUp::None => {}
            FollowUp::Capture(importance, bounds, scale_factor, ocr_permitted) => {
                let req = CaptureRequest {
                    trigger_type: "synthetic_trigger".into(),
                    importance,
                    app_name: "SyntheticApp".into(),
                    window_title: "SyntheticDocument".into(),
                    monitor_id: None,
                    app_bundle_id: Some("test.synthetic.app".into()),
                    window_bounds: bounds,
                    screen_scale_factor: Some(scale_factor),
                    ocr_processing_permitted: ocr_permitted,
                };
                match processor.capture_authorized(&req, follow_permit).await {
                    Ok(frame) => {
                        sample.encode_bytes += payload_bytes(&frame.image_payload);
                        pixel_origin = Some(follow_permit.clone());
                    }
                    Err(CoreError::PermissionDenied { .. }) => sample.revoked_blocked += 1,
                    Err(err) => return Err(err),
                }
                sample
                    .follow_up_us
                    .push(follow_start.elapsed().as_micros() as u64);
            }
            FollowUp::PostThumbnail(bounds) => {
                match processor
                    .thumbnail_authorized(bounds.as_ref(), follow_permit)
                    .await
                {
                    Ok(bytes) => {
                        sample.encode_bytes += bytes.len();
                        storage_latest = Some(follow_permit.clone());
                    }
                    Err(CoreError::PermissionDenied { .. }) => sample.revoked_blocked += 1,
                    Err(err) => return Err(err),
                }
                sample
                    .follow_up_us
                    .push(follow_start.elapsed().as_micros() as u64);
            }
        }

        drop(separate_permit);
        drop(origin);
        // Retained clones stay alive in ring_buffer/context_ocr_previous/storage_latest/pixel_origin.
        sample.max_retained_slots = sample
            .max_retained_slots
            .max(processor.retained_reuse_slot_count());
        sample.tick_us.push(tick_start.elapsed().as_micros() as u64);
    }

    drop((
        ring_buffer,
        context_ocr_previous,
        storage_latest,
        pixel_origin,
    ));
    sample.actual_grabs = grabs.load(Ordering::SeqCst);
    sample.ocr_invocations = ocr_invocations.load(Ordering::SeqCst);
    Ok(sample)
}

struct ScenarioSpec {
    name: &'static str,
    size: (u32, u32),
    ocr: Option<(Duration, usize, bool)>,
    plans: Vec<TickPlan>,
}

fn bounds(x: i32) -> Option<WindowBounds> {
    Some(WindowBounds {
        x,
        y: 80,
        width: 1200,
        height: 760,
    })
}

fn tick(
    frame_idx: usize,
    preview_bounds: Option<WindowBounds>,
    context_ocr: bool,
    revoke_after_preview: bool,
    follow_up: FollowUp,
) -> TickPlan {
    TickPlan {
        skipped_idle: false,
        frame_idx,
        preview_bounds,
        context_ocr,
        revoke_after_preview,
        follow_up,
    }
}

fn build_scenarios() -> Vec<ScenarioSpec> {
    use FollowUp::{Capture as Cap, None as NoFollow, PostThumbnail as Post};
    let (p, s) = (bounds(100), bounds(2040));
    let (plain, bi, slow) = (
        Some((Duration::ZERO, 0, false)),
        Some((Duration::ZERO, 0, true)),
        Some((Duration::from_millis(3), 2, false)),
    );
    let defs = [
        ("static_screen", (320, 180), plain, 10),
        ("same_window_edit_scroll", (320, 180), None, 10),
        ("frequent_app_switch", (320, 180), None, 12),
        ("bilingual_ko_en", (320, 180), bi, 8),
        ("multi_monitor_hidpi", (640, 360), plain, 8),
        ("idle_throttled", (320, 180), None, 15),
        ("battery_or_pause_veto", (320, 180), None, 8),
        ("slow_or_failing_ocr", (320, 180), slow, 8),
    ];
    defs.into_iter()
        .map(|(name, size, ocr, len)| {
            let plans = (0..len)
                .map(|i| match name {
                    "static_screen" => {
                        let f = if i == 9 {
                            Cap(0.6, p, 1.0, false)
                        } else {
                            NoFollow
                        };
                        tick(0, p, true, false, f)
                    }
                    "same_window_edit_scroll" => {
                        let imp = if i % 2 == 0 { 0.85 } else { 0.6 };
                        tick(i % 4, p, false, false, Cap(imp, p, 1.0, false))
                    }
                    "frequent_app_switch" => {
                        let f = if i % 3 == 0 {
                            Cap(0.9, p, 1.0, false)
                        } else {
                            Post(p)
                        };
                        tick(i % 6, p, false, false, f)
                    }
                    "bilingual_ko_en" => tick(i % 4, p, true, false, Cap(0.9, p, 1.0, true)),
                    "multi_monitor_hidpi" => {
                        let pb = if i % 2 == 0 { p } else { s };
                        // Every 4th tick (i=3,7 where pb=s) shifts to p to confirm non-reuse.
                        let cb = if i % 4 == 3 { p } else { pb };
                        tick(i % 4, pb, false, false, Cap(0.9, cb, 2.0, true))
                    }
                    "idle_throttled" => {
                        let f = if i % 10 == 0 { Post(p) } else { NoFollow };
                        TickPlan {
                            skipped_idle: i % 5 != 0,
                            ..tick(0, p, false, false, f)
                        }
                    }
                    "battery_or_pause_veto" => {
                        let f = if i % 4 == 0 {
                            Post(p)
                        } else {
                            Cap(0.9, p, 1.0, false)
                        };
                        tick(i % 4, p, false, i % 2 == 0, f)
                    }
                    _ => tick(i % 4, p, true, i % 3 == 2, Cap(0.9, p, 1.0, true)),
                })
                .collect();
            ScenarioSpec {
                name,
                size,
                ocr,
                plans,
            }
        })
        .collect()
}

async fn run_stability_check() -> Result<StabilityReport, CoreError> {
    let frames: Vec<DynamicImage> = (0..4)
        .map(|i| make_synthetic_frame(64, 36, BENCH_SEED ^ (i as u64 + 900)))
        .collect();
    let p = bounds(100);
    let plans: Vec<TickPlan> = (0..STABILITY_TICKS)
        .map(|i| {
            let f = match i % 4 {
                0 => FollowUp::Capture(0.6, p, 1.0, false),
                1 => FollowUp::PostThumbnail(p),
                2 => FollowUp::Capture(0.2, p, 1.0, false),
                _ => FollowUp::None,
            };
            tick(i % 4, p, false, i % 25 == 24, f)
        })
        .collect();
    let cfg = PlanRunConfig {
        optimized_reuse: true,
        ocr: None,
        measure_legacy_thumb: false,
        thumb_dims: (32, 18),
    };
    let sample = execute_plan(&plans, &frames, &cfg).await?;
    let tail = sample.tick_us.len().saturating_sub(200);
    Ok(StabilityReport {
        ticks: STABILITY_TICKS,
        resolution: "64x36".to_string(),
        actual_grabs: sample.actual_grabs,
        max_retained_slots_after_tick: sample.max_retained_slots,
        revoked_reuse_attempts_blocked: sample.revoked_blocked,
        first_200_tick_p95_us: percentile_us(&sample.tick_us[..200.min(sample.tick_us.len())], 95),
        last_200_tick_p95_us: percentile_us(&sample.tick_us[tail..], 95),
    })
}

async fn run_pair(
    plans: &[TickPlan],
    frames: &[DynamicImage],
    base_cfg: &PlanRunConfig,
    opt_cfg: &PlanRunConfig,
    n: usize,
) -> Result<(ModeMetrics, ModeMetrics), CoreError> {
    let (mut b, mut o) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for _ in 0..n {
        b.push(execute_plan(plans, frames, base_cfg).await?);
        o.push(execute_plan(plans, frames, opt_cfg).await?);
    }
    Ok((aggregate_runs(&b), aggregate_runs(&o)))
}

async fn run_scenario(idx: usize, spec: &ScenarioSpec) -> Result<ScenarioReport, CoreError> {
    let frames: Vec<DynamicImage> = (0..6)
        .map(|f| {
            make_synthetic_frame(
                spec.size.0,
                spec.size.1,
                BENCH_SEED ^ ((idx as u64 + 1) << 16) ^ (f as u64 + 1),
            )
        })
        .collect();
    let make_cfg = |optimized_reuse| PlanRunConfig {
        optimized_reuse,
        ocr: spec.ocr,
        measure_legacy_thumb: true,
        thumb_dims: (THUMB_W, THUMB_H),
    };
    let (base_cfg, opt_cfg) = (make_cfg(false), make_cfg(true));
    let (cold_baseline, cold_optimized) =
        run_pair(&spec.plans, &frames, &base_cfg, &opt_cfg, COLD_RUNS).await?;
    let (warm_baseline, warm_optimized) =
        run_pair(&spec.plans, &frames, &base_cfg, &opt_cfg, WARM_RUNS).await?;
    let saved =
        warm_baseline.actual_grabs_per_run as i64 - warm_optimized.actual_grabs_per_run as i64;
    let pct = if warm_baseline.actual_grabs_per_run > 0 {
        (saved as f64 / warm_baseline.actual_grabs_per_run as f64) * 100.0
    } else {
        0.0
    };
    Ok(ScenarioReport {
        scenario: spec.name.to_string(),
        resolution: format!("{}x{}", spec.size.0, spec.size.1),
        ticks: spec.plans.len(),
        cold_baseline,
        cold_optimized,
        warm_delta: ScenarioDelta {
            grabs_saved_per_run: saved,
            grab_reduction_pct: (pct * 10.0).round() / 10.0,
            tick_p50_delta_us: warm_optimized.tick_total.p50_us as i64
                - warm_baseline.tick_total.p50_us as i64,
            tick_p95_delta_us: warm_optimized.tick_total.p95_us as i64
                - warm_baseline.tick_total.p95_us as i64,
            legacy_thumb_p50_delta_us: warm_optimized.legacy_thumb_encode.p50_us as i64
                - warm_baseline.legacy_thumb_encode.p50_us as i64,
        },
        warm_baseline,
        warm_optimized,
    })
}

fn parse_json_out() -> Result<Option<PathBuf>, String> {
    let mut args = std::env::args().skip(1);
    let mut out = None;
    while let Some(arg) = args.next() {
        if arg != "--json-out" {
            return Err(format!("unsupported argument: {arg}"));
        }
        let path = args
            .next()
            .ok_or_else(|| "missing path after --json-out".to_string())?;
        out = Some(PathBuf::from(path));
    }
    Ok(out)
}

fn print_report(m: &ManifestReport) {
    println!(
        "MK-CAP-04 Synthetic Source Benchmark (kind={}, os={}/{}, profile={}, cold={}, warm={})",
        m.measurement_kind, m.os, m.arch, m.build_profile, m.cold_runs, m.warm_runs,
    );
    println!(
        "NOTE: installed_app_30m_soak_executed=false (unexecuted: {:?})",
        m.unexecuted_scope
    );
    println!(
        "{:<24} {:>9} {:>9} {:>8} {:>10} {:>10} {:>8} {:>8}",
        "scenario", "grabs_b", "grabs_o", "saved%", "p50_b_us", "p50_o_us", "slots", "blocked"
    );
    for r in &m.scenarios {
        println!(
            "{:<24} {:>9} {:>9} {:>7.1}% {:>10} {:>10} {:>8} {:>8}",
            r.scenario,
            r.warm_baseline.actual_grabs_per_run,
            r.warm_optimized.actual_grabs_per_run,
            r.warm_delta.grab_reduction_pct,
            r.warm_baseline.tick_total.p50_us,
            r.warm_optimized.tick_total.p50_us,
            r.warm_optimized.retained_slots_after_tick,
            r.warm_optimized.revoked_reuse_attempts_blocked_per_run,
        );
    }
    let st = &m.long_running_stability;
    println!(
        "stability: ticks={}, grabs={}, max_retained_slots={}, blocked={}, first200_p95_us={}, last200_p95_us={}",
        st.ticks, st.actual_grabs, st.max_retained_slots_after_tick,
        st.revoked_reuse_attempts_blocked, st.first_200_tick_p95_us, st.last_200_tick_p95_us,
    );
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let json_out = parse_json_out().map_err(std::io::Error::other)?;
    let specs = build_scenarios();
    let mut scenarios = Vec::with_capacity(specs.len());
    for (idx, spec) in specs.iter().enumerate() {
        scenarios.push(run_scenario(idx, spec).await?);
    }
    let stability = run_stability_check().await?;
    for r in &scenarios {
        for m in [
            &r.cold_baseline,
            &r.cold_optimized,
            &r.warm_baseline,
            &r.warm_optimized,
        ] {
            if m.retained_slots_after_tick != 0 {
                return Err(std::io::Error::other(format!(
                    "scenario {} retained_slots_after_tick={}",
                    r.scenario, m.retained_slots_after_tick
                ))
                .into());
            }
        }
    }
    if stability.max_retained_slots_after_tick != 0 {
        return Err(std::io::Error::other(format!(
            "stability invariant failed: max_retained_slots_after_tick={}",
            stability.max_retained_slots_after_tick
        ))
        .into());
    }
    let features = [
        cfg!(feature = "native-vision").then_some("native-vision"),
        cfg!(feature = "ocr").then_some("ocr"),
    ]
    .into_iter()
    .flatten()
    .collect();
    let manifest = ManifestReport {
        schema_version: 1,
        issue: 12021,
        measurement_kind: "synthetic_source_benchmark",
        installed_app_30m_soak_executed: false,
        unexecuted_scope: vec![
            "installed_app_30m_continuous_soak",
            "live_os_display_capture",
            "macos_linux_hardware_runs",
        ],
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        build_profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        features,
        seed: BENCH_SEED,
        cold_runs: COLD_RUNS,
        warm_runs: WARM_RUNS,
        scenarios,
        long_running_stability: stability,
    };
    print_report(&manifest);
    if let Some(path) = json_out {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(
            &path,
            format!("{}\n", serde_json::to_string_pretty(&manifest)?),
        )?;
        println!("wrote json report to {}", path.display());
    }
    Ok(())
}
