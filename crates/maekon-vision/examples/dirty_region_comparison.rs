//! Synthetic comparison between `ScreenChangeSource::Regions`
//! (`AuthorizedDirtyRegions::take` + excluded-window subtraction) and
//! `ScreenChangeSource::CaptureComparison` (`AuthorizedScreenProbe` frame
//! capture + tile-signature diff), aligned with the #12021 baseline scenarios.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use image::{DynamicImage, Rgba, RgbaImage};
use maekon_core::config::AppConfig;
use maekon_core::error::CoreError;
use maekon_core::models::context::{WindowBounds, WindowInfo};
use maekon_core::ports::dirty_region::ScreenChangeSource;
use maekon_core::ports::screen_probe::ScreenChangeProbe;
use maekon_core::ports::vision::{
    capture_denied, CaptureAccess, CaptureAuthority, CaptureGuard, CaptureObservationError,
    CaptureObserver, CapturePermit, CaptureScene, CaptureWindow,
};
use maekon_vision::capture::CaptureSource;
use maekon_vision::dirty_region::mask::ScreenRect;
use maekon_vision::dirty_region::{screen_change_source, ChangeListener, ListenerChanges};
use maekon_vision::screen_probe::AuthorizedScreenProbe;
use serde::Serialize;

const COLD_RUNS: usize = 1;
const WARM_RUNS: usize = 5;

#[derive(Serialize)]
struct ComparisonReport {
    schema_version: u32,
    issue: u32,
    measurement_kind: &'static str,
    installed_app_30m_soak_executed: bool,
    unexecuted_scope: Vec<&'static str>,
    os: &'static str,
    arch: &'static str,
    build_profile: &'static str,
    cold_runs: usize,
    warm_runs: usize,
    scenarios: Vec<ScenarioComparison>,
}

#[derive(Serialize)]
struct ScenarioComparison {
    scenario: &'static str,
    resolution: String,
    ticks: usize,
    regions_warm: RegionsMetrics,
    capture_comparison_warm: ComparisonMetrics,
    delta: ComparisonDelta,
}

#[derive(Serialize)]
struct LatencyStats {
    p50_us: u64,
    p95_us: u64,
}

#[derive(Serialize)]
struct RegionsMetrics {
    runs_included: usize,
    calls_per_run: usize,
    screen_grabs_per_run: usize,
    observed_unchanged_per_run: usize,
    observed_changed_per_run: usize,
    not_observed_per_run: usize,
    excluded_subtractions_per_run: usize,
    revoked_blocked_per_run: usize,
    call_latency: LatencyStats,
    run_total: LatencyStats,
}

#[derive(Serialize)]
struct ComparisonMetrics {
    runs_included: usize,
    calls_per_run: usize,
    screen_grabs_per_run: usize,
    changed_detected_per_run: usize,
    revoked_blocked_per_run: usize,
    call_latency: LatencyStats,
    run_total: LatencyStats,
}

#[derive(Serialize)]
struct ComparisonDelta {
    grabs_saved_per_run: usize,
    grab_reduction_pct: f64,
    call_p50_delta_us: i64,
    call_p95_delta_us: i64,
    call_p50_speedup_x: f64,
}

struct SyntheticSwitches {
    revoked: AtomicBool,
}

struct SyntheticGuard {
    switches: Arc<SyntheticSwitches>,
    config: Arc<AppConfig>,
}

impl CaptureGuard for SyntheticGuard {
    fn check(&self, _access: CaptureAccess) -> Result<(), CoreError> {
        if self.switches.revoked.load(Ordering::SeqCst) {
            return Err(capture_denied("synthetic revocation"));
        }
        Ok(())
    }

    fn display_id(&self) -> Option<u32> {
        Some(1)
    }

    fn config_snapshot(&self) -> Option<Arc<AppConfig>> {
        Some(self.config.clone())
    }
}

struct SyntheticAuthority {
    switches: Arc<SyntheticSwitches>,
    config: Arc<AppConfig>,
}

impl CaptureAuthority for SyntheticAuthority {
    fn authorize(&self, _expected: Option<&WindowInfo>) -> Result<CapturePermit, CoreError> {
        if self.switches.revoked.load(Ordering::SeqCst) {
            return Err(capture_denied("synthetic revocation"));
        }
        Ok(CapturePermit::new(Arc::new(SyntheticGuard {
            switches: self.switches.clone(),
            config: self.config.clone(),
        })))
    }
}

struct FixedObserver {
    scene: CaptureScene,
}

impl CaptureObserver for FixedObserver {
    fn check_permission(&self) -> Result<(), CaptureObservationError> {
        Ok(())
    }

    fn observe(&self, _display_id: Option<u32>) -> Result<CaptureScene, CaptureObservationError> {
        Ok(self.scene.clone())
    }
}

struct ScriptedListener {
    queued: Mutex<VecDeque<ListenerChanges>>,
    stopped: AtomicBool,
}

impl ScriptedListener {
    fn new(changes: Vec<ListenerChanges>) -> Arc<Self> {
        Arc::new(Self {
            queued: Mutex::new(changes.into()),
            stopped: AtomicBool::new(false),
        })
    }
}

struct ListenerBox(Arc<ScriptedListener>);

impl ChangeListener for ListenerBox {
    fn drain(&self) -> Result<ListenerChanges, CoreError> {
        if self.0.stopped.load(Ordering::SeqCst) {
            return Err(capture_denied("listener stopped"));
        }
        let next = self
            .0
            .queued
            .lock()
            .map_err(|_| capture_denied("listener lock poisoned"))?
            .pop_front();
        Ok(next.unwrap_or_default())
    }

    fn stop(&self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        if let Ok(mut queued) = self.0.queued.lock() {
            queued.clear();
        }
    }

    fn name(&self) -> &str {
        "synthetic-os-listener"
    }
}

struct SyntheticFrameSource {
    frames: Vec<DynamicImage>,
    cursor: AtomicUsize,
    grabs: AtomicUsize,
}

impl SyntheticFrameSource {
    fn new(frames: Vec<DynamicImage>) -> Arc<Self> {
        Arc::new(Self {
            frames,
            cursor: AtomicUsize::new(0),
            grabs: AtomicUsize::new(0),
        })
    }
}

impl CaptureSource for SyntheticFrameSource {
    fn capture(
        &self,
        _bounds: Option<&WindowBounds>,
        permit: &CapturePermit,
    ) -> Result<(DynamicImage, Option<usize>), CoreError> {
        permit.check(CaptureAccess::Retain)?;
        let index = self.cursor.fetch_add(1, Ordering::SeqCst);
        self.grabs.fetch_add(1, Ordering::SeqCst);
        let frame = self
            .frames
            .get(index)
            .or_else(|| self.frames.last())
            .cloned()
            .ok_or_else(|| capture_denied("no synthetic frame"))?;
        Ok((frame, Some(0)))
    }
}

fn make_frame(width: u32, height: u32, block: Option<(u32, u32, u32, u32)>) -> DynamicImage {
    let mut image = RgbaImage::from_pixel(width, height, Rgba([34, 48, 72, 255]));
    if let Some((x, y, bw, bh)) = block {
        for py in y..y.saturating_add(bh).min(height) {
            for px in x..x.saturating_add(bw).min(width) {
                image.put_pixel(px, py, Rgba([235, 240, 248, 255]));
            }
        }
    }
    DynamicImage::ImageRgba8(image)
}

fn percentile_us(samples: &[u64], pct: usize) -> u64 {
    if samples.is_empty() {
        return 0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_unstable();
    let idx = (sorted.len().saturating_sub(1) * pct) / 100;
    sorted.get(idx).copied().unwrap_or(0)
}

#[derive(Clone, Copy)]
enum ScenarioKind {
    Static,
    EditScroll,
    RapidWindowSwitch,
    ExcludedMasking,
    RevocationVeto,
}

struct ScenarioSpec {
    name: &'static str,
    width: u32,
    height: u32,
    ticks: usize,
    kind: ScenarioKind,
}

impl ScenarioSpec {
    const fn new(
        name: &'static str,
        width: u32,
        height: u32,
        ticks: usize,
        kind: ScenarioKind,
    ) -> Self {
        Self {
            name,
            width,
            height,
            ticks,
            kind,
        }
    }
}

fn build_scene(width: u32, height: u32, include_vault: bool) -> CaptureScene {
    let editor = CaptureWindow {
        native_id: 1,
        pid: 100,
        app_name: "Editor".to_string(),
        title: "Work Notes".to_string(),
        bounds: WindowBounds {
            x: 0,
            y: 0,
            width,
            height,
        },
    };
    let mut windows = vec![editor.clone()];
    if include_vault {
        windows.push(CaptureWindow {
            native_id: 2,
            pid: 200,
            app_name: "Vault".to_string(),
            title: "Secrets".to_string(),
            bounds: WindowBounds {
                x: (width / 2) as i32,
                y: 0,
                width: width / 4,
                height: height / 2,
            },
        });
    }
    CaptureScene {
        foreground: editor,
        display_id: 1,
        display_bounds: WindowBounds {
            x: 0,
            y: 0,
            width,
            height,
        },
        windows,
    }
}

fn build_config() -> Arc<AppConfig> {
    let mut config = AppConfig::default_config();
    config.privacy.excluded_apps = vec!["Vault".to_string()];
    Arc::new(config)
}

fn build_listener_changes(spec: &ScenarioSpec) -> Vec<ListenerChanges> {
    let mut list = Vec::with_capacity(spec.ticks);
    for tick in 0..spec.ticks {
        let entry = match spec.kind {
            ScenarioKind::Static => ListenerChanges::default(),
            ScenarioKind::EditScroll => {
                let x = ((tick as i64) * 12) % (i64::from(spec.width).saturating_sub(64).max(1));
                ListenerChanges {
                    rects: vec![ScreenRect {
                        left: x,
                        top: 24,
                        right: x + 64,
                        bottom: 48,
                    }],
                    windows_changed: false,
                }
            }
            ScenarioKind::RapidWindowSwitch => ListenerChanges {
                rects: vec![ScreenRect {
                    left: 0,
                    top: 0,
                    right: i64::from(spec.width / 2),
                    bottom: i64::from(spec.height / 2),
                }],
                windows_changed: tick % 2 == 0,
            },
            ScenarioKind::ExcludedMasking => {
                let half_x = i64::from(spec.width / 2);
                ListenerChanges {
                    rects: vec![ScreenRect {
                        left: half_x.saturating_sub(40),
                        top: 10,
                        right: half_x + 80,
                        bottom: 40,
                    }],
                    windows_changed: false,
                }
            }
            ScenarioKind::RevocationVeto => ListenerChanges {
                rects: vec![ScreenRect {
                    left: 10,
                    top: 10,
                    right: 50,
                    bottom: 40,
                }],
                windows_changed: false,
            },
        };
        list.push(entry);
    }
    list
}

fn build_frames(spec: &ScenarioSpec) -> Vec<DynamicImage> {
    let base = make_frame(spec.width, spec.height, None);
    let mut frames = Vec::with_capacity(spec.ticks);
    for tick in 0..spec.ticks {
        let frame = match spec.kind {
            ScenarioKind::Static => base.clone(),
            ScenarioKind::EditScroll
            | ScenarioKind::RapidWindowSwitch
            | ScenarioKind::ExcludedMasking
            | ScenarioKind::RevocationVeto => {
                let x = ((tick as u32) * 12) % spec.width.saturating_sub(32).max(1);
                make_frame(spec.width, spec.height, Some((x, 16, 32, 16)))
            }
        };
        frames.push(frame);
    }
    frames
}

struct RegionsRun {
    call_latencies: Vec<u64>,
    total_us: u64,
    unchanged: usize,
    changed: usize,
    not_observed: usize,
    excluded_subtractions: usize,
    revoked_blocked: usize,
}

struct ComparisonRun {
    call_latencies: Vec<u64>,
    total_us: u64,
    grabs: usize,
    changed_detected: usize,
    revoked_blocked: usize,
}

fn run_regions_once(
    spec: &ScenarioSpec,
    config: &Arc<AppConfig>,
) -> Result<RegionsRun, Box<dyn std::error::Error>> {
    let switches = Arc::new(SyntheticSwitches {
        revoked: AtomicBool::new(false),
    });
    let authority: Arc<dyn CaptureAuthority> = Arc::new(SyntheticAuthority {
        switches: switches.clone(),
        config: config.clone(),
    });
    let include_vault = matches!(spec.kind, ScenarioKind::ExcludedMasking);
    let observer: Arc<dyn CaptureObserver> = Arc::new(FixedObserver {
        scene: build_scene(spec.width, spec.height, include_vault),
    });
    let listener = ScriptedListener::new(build_listener_changes(spec));
    let source = screen_change_source(
        |_permit| Some(Box::new(ListenerBox(listener.clone())) as Box<dyn ChangeListener>),
        authority,
        observer,
    );
    let ScreenChangeSource::Regions(regions_source) = source else {
        return Err("expected ScreenChangeSource::Regions".into());
    };

    let mut call_latencies = Vec::with_capacity(spec.ticks);
    let mut unchanged = 0usize;
    let mut changed = 0usize;
    let mut not_observed = 0usize;
    let mut excluded_subtractions = 0usize;
    let mut revoked_blocked = 0usize;

    let run_start = Instant::now();
    for tick in 0..spec.ticks {
        if matches!(spec.kind, ScenarioKind::RevocationVeto) && tick == spec.ticks / 2 {
            switches.revoked.store(true, Ordering::SeqCst);
        }
        let started = Instant::now();
        let outcome = regions_source.take();
        let elapsed_us = started.elapsed().as_micros() as u64;
        call_latencies.push(elapsed_us);
        match outcome {
            Ok(regions) if regions.is_empty() => unchanged += 1,
            Ok(regions) => {
                changed += 1;
                if include_vault {
                    let half_x = spec.width / 2;
                    let all_clipped = regions.rects().iter().all(|r| r.right <= half_x);
                    if !all_clipped {
                        return Err("excluded window bounds leaked into dirty regions".into());
                    }
                    excluded_subtractions += 1;
                }
            }
            Err(CoreError::PermissionDenied { .. }) => {
                not_observed += 1;
                if switches.revoked.load(Ordering::SeqCst) {
                    revoked_blocked += 1;
                }
            }
            Err(other) => return Err(format!("unexpected take error: {other}").into()),
        }
    }
    let total_us = run_start.elapsed().as_micros() as u64;
    Ok(RegionsRun {
        call_latencies,
        total_us,
        unchanged,
        changed,
        not_observed,
        excluded_subtractions,
        revoked_blocked,
    })
}

async fn run_comparison_once(
    spec: &ScenarioSpec,
    config: &Arc<AppConfig>,
) -> Result<ComparisonRun, Box<dyn std::error::Error>> {
    let switches = Arc::new(SyntheticSwitches {
        revoked: AtomicBool::new(false),
    });
    let authority: Arc<dyn CaptureAuthority> = Arc::new(SyntheticAuthority {
        switches: switches.clone(),
        config: config.clone(),
    });
    let frame_source = SyntheticFrameSource::new(build_frames(spec));
    let probe = AuthorizedScreenProbe::new(frame_source.clone(), authority);

    let mut call_latencies = Vec::with_capacity(spec.ticks);
    let mut previous = None;
    let mut changed_detected = 0usize;
    let mut revoked_blocked = 0usize;

    let run_start = Instant::now();
    for tick in 0..spec.ticks {
        if matches!(spec.kind, ScenarioKind::RevocationVeto) && tick == spec.ticks / 2 {
            switches.revoked.store(true, Ordering::SeqCst);
        }
        let started = Instant::now();
        let outcome = probe.sample().await;
        let elapsed_us = started.elapsed().as_micros() as u64;
        call_latencies.push(elapsed_us);
        match outcome {
            Ok(sample) => {
                if let Some(ref prev) = previous {
                    if sample.diff(prev).is_changed() {
                        changed_detected += 1;
                    }
                }
                previous = Some(sample);
            }
            Err(CoreError::PermissionDenied { .. }) => {
                revoked_blocked += 1;
            }
            Err(other) => return Err(format!("unexpected probe error: {other}").into()),
        }
    }
    let total_us = run_start.elapsed().as_micros() as u64;
    let grabs = frame_source.grabs.load(Ordering::SeqCst);
    Ok(ComparisonRun {
        call_latencies,
        total_us,
        grabs,
        changed_detected,
        revoked_blocked,
    })
}

async fn run_scenario(
    spec: &ScenarioSpec,
    config: &Arc<AppConfig>,
) -> Result<ScenarioComparison, Box<dyn std::error::Error>> {
    for _ in 0..COLD_RUNS {
        let _ = run_regions_once(spec, config)?;
        let _ = run_comparison_once(spec, config).await?;
    }

    let mut reg_calls = Vec::new();
    let mut reg_totals = Vec::new();
    let mut reg_unchanged = 0usize;
    let mut reg_changed = 0usize;
    let mut reg_not_observed = 0usize;
    let mut reg_excluded = 0usize;
    let mut reg_revoked = 0usize;

    let mut cmp_calls = Vec::new();
    let mut cmp_totals = Vec::new();
    let mut cmp_grabs = 0usize;
    let mut cmp_changed = 0usize;
    let mut cmp_revoked = 0usize;

    for _ in 0..WARM_RUNS {
        let reg = run_regions_once(spec, config)?;
        reg_calls.extend(reg.call_latencies);
        reg_totals.push(reg.total_us);
        reg_unchanged = reg.unchanged;
        reg_changed = reg.changed;
        reg_not_observed = reg.not_observed;
        reg_excluded = reg.excluded_subtractions;
        reg_revoked = reg.revoked_blocked;

        let cmp = run_comparison_once(spec, config).await?;
        cmp_calls.extend(cmp.call_latencies);
        cmp_totals.push(cmp.total_us);
        cmp_grabs = cmp.grabs;
        cmp_changed = cmp.changed_detected;
        cmp_revoked = cmp.revoked_blocked;
    }

    let reg_p50 = percentile_us(&reg_calls, 50);
    let reg_p95 = percentile_us(&reg_calls, 95);
    let cmp_p50 = percentile_us(&cmp_calls, 50);
    let cmp_p95 = percentile_us(&cmp_calls, 95);
    let speedup = if reg_p50 > 0 {
        ((cmp_p50 as f64 / reg_p50 as f64) * 10.0).round() / 10.0
    } else {
        0.0
    };
    let grab_reduction_pct = if cmp_grabs > 0 { 100.0 } else { 0.0 };

    Ok(ScenarioComparison {
        scenario: spec.name,
        resolution: format!("{}x{}", spec.width, spec.height),
        ticks: spec.ticks,
        regions_warm: RegionsMetrics {
            runs_included: WARM_RUNS,
            calls_per_run: spec.ticks,
            screen_grabs_per_run: 0,
            observed_unchanged_per_run: reg_unchanged,
            observed_changed_per_run: reg_changed,
            not_observed_per_run: reg_not_observed,
            excluded_subtractions_per_run: reg_excluded,
            revoked_blocked_per_run: reg_revoked,
            call_latency: LatencyStats {
                p50_us: reg_p50,
                p95_us: reg_p95,
            },
            run_total: LatencyStats {
                p50_us: percentile_us(&reg_totals, 50),
                p95_us: percentile_us(&reg_totals, 95),
            },
        },
        capture_comparison_warm: ComparisonMetrics {
            runs_included: WARM_RUNS,
            calls_per_run: spec.ticks,
            screen_grabs_per_run: cmp_grabs,
            changed_detected_per_run: cmp_changed,
            revoked_blocked_per_run: cmp_revoked,
            call_latency: LatencyStats {
                p50_us: cmp_p50,
                p95_us: cmp_p95,
            },
            run_total: LatencyStats {
                p50_us: percentile_us(&cmp_totals, 50),
                p95_us: percentile_us(&cmp_totals, 95),
            },
        },
        delta: ComparisonDelta {
            grabs_saved_per_run: cmp_grabs,
            grab_reduction_pct,
            call_p50_delta_us: (reg_p50 as i64) - (cmp_p50 as i64),
            call_p95_delta_us: (reg_p95 as i64) - (cmp_p95 as i64),
            call_p50_speedup_x: speedup,
        },
    })
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut json_out: Option<PathBuf> = None;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--json-out" => {
                let path = args.next().ok_or("missing path after --json-out")?;
                json_out = Some(PathBuf::from(path));
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
    }

    let config = build_config();
    let specs = [
        ScenarioSpec::new("static_screen_320x180", 320, 180, 10, ScenarioKind::Static),
        ScenarioSpec::new(
            "static_screen_1920x1080",
            1920,
            1080,
            10,
            ScenarioKind::Static,
        ),
        ScenarioSpec::new(
            "same_window_edit_scroll_320x180",
            320,
            180,
            10,
            ScenarioKind::EditScroll,
        ),
        ScenarioSpec::new(
            "same_window_edit_scroll_1920x1080",
            1920,
            1080,
            10,
            ScenarioKind::EditScroll,
        ),
        ScenarioSpec::new(
            "rapid_window_switch_1920x1080",
            1920,
            1080,
            12,
            ScenarioKind::RapidWindowSwitch,
        ),
        ScenarioSpec::new(
            "excluded_window_masking_1920x1080",
            1920,
            1080,
            10,
            ScenarioKind::ExcludedMasking,
        ),
        ScenarioSpec::new(
            "revocation_veto_320x180",
            320,
            180,
            8,
            ScenarioKind::RevocationVeto,
        ),
    ];

    let mut scenarios = Vec::with_capacity(specs.len());
    for spec in &specs {
        scenarios.push(run_scenario(spec, &config).await?);
    }

    let report = ComparisonReport {
        schema_version: 1,
        issue: 13680,
        measurement_kind: "synthetic_source_comparison",
        installed_app_30m_soak_executed: false,
        unexecuted_scope: vec![
            "installed_app_30m_continuous_soak",
            "multi_monitor_physical_dpi_rotation_matrix",
            "macos_screencapturekit_hardware_runs",
        ],
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
        build_profile: if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        cold_runs: COLD_RUNS,
        warm_runs: WARM_RUNS,
        scenarios,
    };

    let serialized = serde_json::to_string_pretty(&report)?;
    if let Some(path) = json_out {
        std::fs::write(path, &serialized)?;
    }
    println!("{serialized}");
    Ok(())
}
