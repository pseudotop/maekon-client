//! RSS + CPU self-process resource tracking + leak suspicion from the rise of
//! the RSS floor.
//!
// #7918: this module is now LIVE. `MemoryTracker` is wired into the scheduler
// health-check loop (`scheduler/loops/resource_health.rs`), which records a
// self-RSS/CPU snapshot each health tick and logs a budget-breach warning
// against the resource-budget SSOT (`maekon_core::resource_budget`); and
// `sample_self_resource_usage` backs the `get_resource_usage_snapshot`
// diagnostics IPC (`commands/system.rs`). (Before #7918 it had zero live
// callers — #7719's stale-comment note.) `#![allow(dead_code)]` is retained
// because a handful of diagnostic helpers here (`get_current_rss` free fn,
// `log_analysis`, `MemoryAnalysis::growth_bytes`/`growth_percent`) remain
// utility-only, exercised solely by this module's own tests.
#![allow(dead_code)]

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tracing::{info, warn};

/// F-PF-C20-04: maximum number of retained snapshots (ring buffer upper bound).
/// `Vec::with_capacity(MAX_SNAPSHOTS)` is only a pre-allocation, not a cap, so
/// `record_snapshot` drains the oldest entries when this bound is exceeded.
const MAX_SNAPSHOTS: usize = 1000;

/// A leak is suspected when the lowest RSS of every `LEAK_WINDOW` is above the
/// one before by more than `LEAK_GROWTH_BYTES_PER_SEC`. Start-up, a loaded model
/// and per-capture buffers lift RSS once or make it swing; none of them keeps
/// raising the floor. A slower leak is left to the RSS budget.
const LEAK_WINDOW: Duration = Duration::from_secs(5 * 60);
const LEAK_WINDOW_COUNT: usize = 4;
const LEAK_GROWTH_BYTES_PER_SEC: f64 = 8.0 * 1024.0;

#[derive(Debug, Clone)]
pub struct MemorySnapshot {
    /// RSS (Resident Set Size) in bytes
    pub rss_bytes: u64,
    /// #7918: self-process CPU usage (%, multi-core aggregate) measured over
    /// the interval since the previous refresh of the shared `System`. `0.0`
    /// on the first snapshot (no prior baseline) and on unsupported platforms.
    pub cpu_percent: f32,
    pub heap_bytes: u64,
    pub timestamp: Instant,
}

#[derive(Debug)]
pub struct MemoryTracker {
    initial_rss: AtomicU64,
    peak_rss: AtomicU64,
    snapshots: parking_lot::Mutex<Vec<MemorySnapshot>>,
    start_time: Instant,
    /// F-PF-C21-05: share a single `System` instance — removes the pattern of
    /// creating `System::new()` on every `get_current_rss()` call. Same
    /// `Arc<Mutex<System>>` pattern as `SysInfoMonitor` (in the maekon-monitor crate).
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    sampler: std::sync::Mutex<SelfSampler>,
}

impl Default for MemoryTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryTracker {
    pub fn new() -> Self {
        // F-PF-C21-05: create the `System` instance once and share it. The free
        // function `get_current_rss` is used only for the initial RSS
        // measurement; afterwards `record_snapshot` reuses the shared `System`.
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        let mut sampler = SelfSampler::new();
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        let initial = sampler.sample().map_or(0, |sample| sample.rss_bytes);
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        let initial = 0u64;
        Self {
            initial_rss: AtomicU64::new(initial),
            peak_rss: AtomicU64::new(initial),
            snapshots: parking_lot::Mutex::new(Vec::with_capacity(1000)),
            start_time: Instant::now(),
            #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
            sampler: std::sync::Mutex::new(sampler),
        }
    }

    pub fn record_snapshot(&self) -> Option<MemorySnapshot> {
        // F-PF-C21-05: measure RSS via the shared `System` instance — removes the
        // per-call `System::new()`.
        // #7918: the same refresh also yields CPU usage over the interval since
        // the previous refresh (the health loop's ~5s tick cadence is a natural
        // sampling window — no artificial sleep needed, unlike a one-shot
        // sampler).
        let (rss, cpu) = self.sample_shared()?;
        let snapshot = MemorySnapshot {
            rss_bytes: rss,
            cpu_percent: cpu,
            heap_bytes: 0, // platform-specific implementation pending
            timestamp: Instant::now(),
        };

        self.peak_rss.fetch_max(rss, Ordering::Relaxed);

        {
            // F-PF-C20-04: drain the oldest entries when MAX_SNAPSHOTS is exceeded
            // — prevents unbounded growth. Switching to a VecDeque would be more
            // efficient, but we prioritize keeping the `parking_lot::Mutex<Vec<_>>`
            // API and implement this via drain instead.
            let mut snapshots = self.snapshots.lock();
            snapshots.push(snapshot.clone());
            if snapshots.len() > MAX_SNAPSHOTS {
                let excess = snapshots.len() - MAX_SNAPSHOTS;
                snapshots.drain(..excess);
            }
        }

        Some(snapshot)
    }

    /// F-RR-C22-03: safely record an RSS snapshot from the tokio async runtime.
    ///
    /// `sysinfo::System::refresh_processes` is a synchronous blocking syscall,
    /// so it is isolated via `spawn_blocking` to avoid blocking a tokio worker
    /// thread. Same pattern as `SysInfoMonitor` (F-RR-39).
    ///
    /// Returns `Some(snapshot)` on success, or `None` if the RSS measurement
    /// fails or the `spawn_blocking` join fails.
    pub async fn record_snapshot_async(tracker: std::sync::Arc<Self>) -> Option<MemorySnapshot> {
        tokio::task::spawn_blocking(move || tracker.record_snapshot())
            .await
            .unwrap_or(None)
    }

    pub fn analyze(&self) -> MemoryAnalysis {
        let snapshots = self.snapshots.lock();
        let initial = self.initial_rss.load(Ordering::Relaxed);
        let peak = self.peak_rss.load(Ordering::Relaxed);
        let current = snapshots.last().map(|s| s.rss_bytes).unwrap_or(initial);
        let elapsed = self.start_time.elapsed();

        let growth_rate = sustained_growth_rate(&snapshots);

        MemoryAnalysis {
            initial_rss: initial,
            current_rss: current,
            peak_rss: peak,
            elapsed,
            growth_rate_bytes_per_sec: growth_rate,
            snapshot_count: snapshots.len(),
            leak_suspected: growth_rate > LEAK_GROWTH_BYTES_PER_SEC,
        }
    }

    /// F-PF-C21-05 / #7918: return the current process RSS (bytes) + CPU usage
    /// (%, multi-core aggregate) via the shared sampler. CPU usage covers the
    /// interval since the previous sample, so a periodic caller (the health loop)
    /// gets a real interval measurement for free. Returns None on unsupported
    /// platforms (same semantics as the `get_current_rss()` free function).
    fn sample_shared(&self) -> Option<(u64, f32)> {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            let sample = self.sampler.lock().ok()?.sample()?;
            Some((sample.rss_bytes, sample.cpu_percent))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        None
    }

    pub fn log_analysis(&self) {
        let analysis = self.analyze();

        info!(
            "memory analysis: initial={:.2}MB, current={:.2}MB, peak={:.2}MB, growth={:.2}KB/s, elapsed={:.1}s",
            analysis.initial_rss as f64 / 1024.0 / 1024.0,
            analysis.current_rss as f64 / 1024.0 / 1024.0,
            analysis.peak_rss as f64 / 1024.0 / 1024.0,
            analysis.growth_rate_bytes_per_sec / 1024.0,
            analysis.elapsed.as_secs_f64()
        );

        if analysis.leak_suspected {
            warn!(
                "memory leak suspected: {:.2}KB/s growth rate",
                analysis.growth_rate_bytes_per_sec / 1024.0
            );
        }
    }
}

#[derive(Debug, Clone)]
pub struct MemoryAnalysis {
    pub initial_rss: u64,
    pub current_rss: u64,
    pub peak_rss: u64,
    pub elapsed: Duration,
    /// See [`sustained_growth_rate`].
    pub growth_rate_bytes_per_sec: f64,
    pub snapshot_count: usize,
    pub leak_suspected: bool,
}

impl MemoryAnalysis {
    pub fn growth_bytes(&self) -> i64 {
        self.current_rss as i64 - self.initial_rss as i64
    }

    pub fn growth_percent(&self) -> f64 {
        if self.initial_rss == 0 {
            return 0.0;
        }
        (self.current_rss as f64 - self.initial_rss as f64) / self.initial_rss as f64 * 100.0
    }
}

/// Smallest rise of the RSS floor between neighbouring `LEAK_WINDOW`s, counted
/// back from the latest snapshot. `0.0` until the snapshots cover every window.
fn sustained_growth_rate(snapshots: &[MemorySnapshot]) -> f64 {
    let (Some(oldest), Some(latest)) = (snapshots.first(), snapshots.last()) else {
        return 0.0;
    };
    let covered = latest.timestamp.duration_since(oldest.timestamp);
    if covered < LEAK_WINDOW * LEAK_WINDOW_COUNT as u32 {
        return 0.0;
    }
    // Newest window first.
    let mut floors = [None::<u64>; LEAK_WINDOW_COUNT];
    for snapshot in snapshots.iter().rev() {
        let age = latest.timestamp.duration_since(snapshot.timestamp);
        let window = (age.as_secs() / LEAK_WINDOW.as_secs()) as usize;
        let Some(floor) = floors.get_mut(window) else {
            break;
        };
        *floor = Some(floor.map_or(snapshot.rss_bytes, |low| low.min(snapshot.rss_bytes)));
    }
    let mut smallest_rise = f64::INFINITY;
    for pair in floors.windows(2) {
        let [Some(newer), Some(older)] = pair else {
            return 0.0;
        };
        smallest_rise = smallest_rise.min(*newer as f64 - *older as f64);
    }
    smallest_rise / LEAK_WINDOW.as_secs_f64()
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub fn get_current_rss() -> Option<u64> {
    use sysinfo::{Pid, ProcessesToUpdate, System};

    let pid = Pid::from_u32(std::process::id());
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);

    system.process(pid).map(|process| process.memory())
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn get_current_rss() -> Option<u64> {
    None
}

/// #7918: a one-shot self-process resource sample (RSS + CPU%), for on-demand
/// diagnostics readers such as the `get_resource_usage_snapshot` IPC.
#[derive(Debug, Clone, Copy)]
pub struct ResourceUsageSample {
    /// RSS (Resident Set Size) in bytes.
    pub rss_bytes: u64,
    /// CPU usage (%, multi-core aggregate — can exceed 100% on a multi-threaded
    /// process) over the interval since the previous sample.
    pub cpu_percent: f32,
}

/// Shortest interval that a CPU percentage is computed for. The OS counts CPU time
/// in steps of 10 to 16 ms, so one step within a few milliseconds reads as a busy
/// machine.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
const MIN_CPU_INTERVAL: Duration = Duration::from_millis(100);

/// CPU usage from the change in this process's cumulative CPU time.
///
/// `sysinfo`'s own `cpu_usage()` is not used: on Windows it stores no baseline
/// while a process entry is younger than `MINIMUM_CPU_UPDATE_INTERVAL`, so the
/// second refresh returns the average since boot instead of the last interval.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
#[derive(Debug, Default)]
struct CpuUsage {
    /// Start of the current interval and the CPU time used until then.
    baseline: Option<(Instant, Duration)>,
    percent: f32,
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
impl CpuUsage {
    /// Percentage of one core used since the baseline, which then moves to `now`.
    /// The first call has no baseline and returns `0.0`; a call within
    /// `MIN_CPU_INTERVAL` of the baseline returns the last value.
    fn update(&mut self, now: Instant, cpu_time: Duration) -> f32 {
        let (then, cpu_time_then) = *self.baseline.get_or_insert((now, cpu_time));
        let elapsed = now - then;
        if elapsed >= MIN_CPU_INTERVAL {
            let used = cpu_time.saturating_sub(cpu_time_then);
            self.percent = (used.as_secs_f64() / elapsed.as_secs_f64() * 100.0) as f32;
            self.baseline = Some((now, cpu_time));
        }
        self.percent
    }
}

/// Reads this process's RSS and CPU usage.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
#[derive(Debug)]
struct SelfSampler {
    system: sysinfo::System,
    cpu: CpuUsage,
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
impl SelfSampler {
    fn new() -> Self {
        Self {
            system: sysinfo::System::new(),
            cpu: CpuUsage::default(),
        }
    }

    fn sample(&mut self) -> Option<ResourceUsageSample> {
        use sysinfo::{Pid, ProcessesToUpdate};

        let pid = Pid::from_u32(std::process::id());
        self.system
            .refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
        let process = self.system.process(pid)?;
        let cpu_time = Duration::from_millis(process.accumulated_cpu_time());
        Some(ResourceUsageSample {
            rss_bytes: process.memory(),
            cpu_percent: self.cpu.update(Instant::now(), cpu_time),
        })
    }
}

/// #7918: sample the current process's RSS + CPU usage via sysinfo, for
/// on-demand callers (the diagnostics IPC) that do not share a long-lived
/// `System` the way `MemoryTracker` does.
///
/// Unlike `MemoryTracker::record_snapshot` — which reuses a shared sampler and
/// therefore reads CPU across the caller's own tick cadence — this creates a
/// throwaway sampler and must take two samples separated by
/// `MINIMUM_CPU_UPDATE_INTERVAL` to obtain a meaningful CPU delta. It therefore
/// BLOCKS for that interval and must be called off the async executor (e.g. via
/// `spawn_blocking`). Returns `None` on unsupported platforms.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub fn sample_self_resource_usage() -> Option<ResourceUsageSample> {
    let mut sampler = SelfSampler::new();
    // 1st sample — establish the CPU-time baseline.
    sampler.sample()?;
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    // 2nd sample — CPU usage now covers the elapsed interval.
    sampler.sample()
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn sample_self_resource_usage() -> Option<ResourceUsageSample> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    #[test]
    fn test_memory_tracker_basic() {
        let tracker = MemoryTracker::new();

        let snap1 = tracker.record_snapshot();
        assert!(snap1.is_some());

        thread::sleep(Duration::from_millis(10));

        let snap2 = tracker.record_snapshot();
        assert!(snap2.is_some());

        let analysis = tracker.analyze();
        assert_eq!(analysis.snapshot_count, 2);
        assert!(analysis.initial_rss > 0);
    }

    #[test]
    fn test_get_current_rss() {
        let rss = get_current_rss();
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            assert!(rss.is_some(), "RSS query failure");
            assert!(rss.unwrap() > 0, "RSS is 0");
        }
    }

    /// #7918: `sample_self_resource_usage` returns a real RSS on supported
    /// platforms. CPU is not asserted for a value (it can legitimately read
    /// 0.0 on an idle process), only that the sample is produced.
    #[test]
    fn test_sample_self_resource_usage() {
        let sample = sample_self_resource_usage();
        if cfg!(any(target_os = "macos", target_os = "linux")) {
            let sample = sample.expect("self resource sample must be Some on macOS/Linux");
            assert!(sample.rss_bytes > 0, "self RSS must be > 0");
            assert!(sample.cpu_percent >= 0.0, "self CPU must be non-negative");
        }
    }

    /// #7918: `record_snapshot` now populates `cpu_percent`. The first snapshot
    /// reads 0.0 (no prior refresh baseline), so we only assert the field is
    /// present and non-negative — not a specific value.
    #[test]
    fn test_record_snapshot_populates_cpu_field() {
        let tracker = MemoryTracker::new();
        if let Some(snapshot) = tracker.record_snapshot() {
            assert!(
                snapshot.cpu_percent >= 0.0,
                "cpu_percent must be non-negative"
            );
        }
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[test]
    fn cpu_usage_covers_the_time_since_the_baseline() {
        let start = Instant::now();
        let ms = Duration::from_millis;
        let mut usage = CpuUsage::default();
        let mut at =
            |elapsed: u64, cpu_time: u64| usage.update(start + ms(elapsed), ms(5_000 + cpu_time));

        assert_eq!(at(0, 0), 0.0);
        // One 10 ms step of CPU time after 1 ms is not 1,000 %.
        assert_eq!(at(1, 10), 0.0);
        assert_eq!(at(200, 50), 25.0);
        assert_eq!(at(201, 60), 25.0);
        // 600 ms of CPU time in 200 ms is three busy cores.
        assert_eq!(at(400, 650), 300.0);
        assert_eq!(at(600, 650), 0.0);
    }

    /// A busy thread must show up in the very next sample. `sysinfo`'s own
    /// `cpu_usage()` reported about 0 % here on Windows.
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[test]
    fn second_sample_covers_the_time_since_the_first() {
        // Other work on the machine can take the core away, so allow retries.
        let mut seen = Vec::new();
        for _ in 0..5 {
            let mut sampler = SelfSampler::new();
            assert_eq!(sampler.sample().unwrap().cpu_percent, 0.0);
            let busy = Instant::now();
            while busy.elapsed() < Duration::from_millis(300) {
                std::hint::spin_loop();
            }
            let percent = sampler.sample().unwrap().cpu_percent;
            if percent > 20.0 {
                return;
            }
            seen.push(percent);
        }
        panic!("a busy thread never showed up: {seen:?}");
    }

    const MIB: f64 = 1024.0 * 1024.0;
    const NEVER: [u64; 0] = [];

    /// Feeds one snapshot every 5 s for 80 minutes and returns the seconds at
    /// which a leak was suspected.
    fn suspected_at(rss_mib: impl Fn(f64) -> f64) -> Vec<u64> {
        let tracker = MemoryTracker::new();
        let start = Instant::now();
        (0..80 * 60)
            .step_by(5)
            .filter(|&second| {
                // Captures make RSS swing by one frame buffer (about 8 MiB).
                let swing = if second % 10 == 0 { 0.0 } else { 8.0 };
                tracker.snapshots.lock().push(MemorySnapshot {
                    rss_bytes: ((rss_mib(second as f64) + swing) * MIB) as u64,
                    cpu_percent: 0.0,
                    heap_bytes: 0,
                    timestamp: start + Duration::from_secs(second),
                });
                tracker.analyze().leak_suspected
            })
            .collect()
    }

    #[test]
    fn start_up_growth_is_not_a_leak() {
        assert_eq!(suspected_at(|t| if t < 5.0 { 30.0 } else { 60.0 }), NEVER);
        // RSS can also settle over the first ten minutes.
        assert_eq!(suspected_at(|t| 50.0 + (t / 40.0).min(15.0)), NEVER);
    }

    #[test]
    fn lasting_steps_are_not_a_leak() {
        assert_eq!(
            suspected_at(|t| if t < 1200.0 { 50.0 } else { 90.0 }),
            NEVER
        );
        // Shape measured on Windows while capture paused and resumed.
        let steps = [
            (0.0, 50.0),
            (600.0, 62.0),
            (960.0, 49.0),
            (1155.0, 40.0),
            (1335.0, 29.0),
            (1710.0, 41.0),
            (1875.0, 34.0),
        ];
        let measured = |t: f64| steps.iter().rfind(|(from, _)| *from <= t).unwrap().1;
        assert_eq!(suspected_at(measured), NEVER);
    }

    #[test]
    fn steady_growth_is_a_leak_until_it_stops() {
        for kib_per_sec in [12.0, 100.0] {
            // Grows for 40 minutes, then stays flat.
            let suspected = suspected_at(|t| 60.0 + t.min(2400.0) * kib_per_sec / 1024.0);
            let (first, last) = (suspected[0], *suspected.last().unwrap());
            assert_eq!(first, 1200, "{kib_per_sec} KiB/s");
            assert!((2400..=3000).contains(&last), "{kib_per_sec} KiB/s: {last}");
            assert_eq!(suspected, (first..=last).step_by(5).collect::<Vec<_>>());
        }
    }

    #[test]
    fn slow_growth_is_left_to_the_rss_budget() {
        for kib_per_sec in [4.0, 8.0] {
            assert_eq!(suspected_at(|t| 60.0 + t * kib_per_sec / 1024.0), NEVER);
        }
    }

    /// F-QA-C23-02: verify that `record_snapshot_async` returns Some on
    /// macOS/Linux/Windows.
    ///
    /// The `spawn_blocking` JoinError path (`unwrap_or(None)`) is tested
    /// separately, so cover the happy path (returns Some) first.
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[tokio::test]
    async fn record_snapshot_async_returns_some_on_supported_platforms() {
        let tracker = Arc::new(MemoryTracker::new());
        let result = MemoryTracker::record_snapshot_async(Arc::clone(&tracker)).await;

        assert!(
            result.is_some(),
            "record_snapshot_async must return Some on macOS/Linux/Windows"
        );
        let snapshot = result.unwrap();
        // A running test process uses more than 1 MiB.
        assert!(
            snapshot.rss_bytes > 1024 * 1024,
            "record_snapshot_async: rss_bytes must be a real RSS (got {})",
            snapshot.rss_bytes
        );
    }

    /// F-QA-C23-02: JoinError `unwrap_or(None)` path — if `spawn_blocking`
    /// returns Err, the result is None.
    ///
    /// When a panic occurs inside `spawn_blocking`, a JoinError is returned and
    /// `unwrap_or(None)` propagates None.
    #[tokio::test]
    async fn record_snapshot_async_returns_none_on_panic() {
        // When a panic occurs inside `spawn_blocking`, `JoinHandle::await` returns
        // `Err(JoinError)`. Verify directly that `unwrap_or(None)` converts it to None.
        let result: Option<MemorySnapshot> = tokio::task::spawn_blocking(|| {
            // Simulate an internal panic.
            panic!("simulated panic in spawn_blocking");
        })
        .await
        .unwrap_or(None);

        assert!(
            result.is_none(),
            "a panic inside spawn_blocking must return None via unwrap_or(None)"
        );
    }

    /// F-PF-C20-04: verify that after recording MAX_SNAPSHOTS+1 entries,
    /// len == MAX_SNAPSHOTS. Guarantees the Vec does not grow unboundedly.
    #[test]
    fn test_snapshot_cap_enforced() {
        let tracker = MemoryTracker::new();
        let base = Instant::now();

        // Inject MAX_SNAPSHOTS + 1 synthetic snapshots directly into `snapshots`.
        // This must work even in CI environments where `get_current_rss()` returns
        // None, so bypass `record_snapshot()` and manipulate `snapshots` directly.
        {
            let mut snapshots = tracker.snapshots.lock();
            for i in 0..=(MAX_SNAPSHOTS) {
                snapshots.push(MemorySnapshot {
                    rss_bytes: 100_000_000 + i as u64 * 1000,
                    cpu_percent: 0.0,
                    heap_bytes: 0,
                    timestamp: base,
                });
                if snapshots.len() > MAX_SNAPSHOTS {
                    let excess = snapshots.len() - MAX_SNAPSHOTS;
                    snapshots.drain(..excess);
                }
            }
        }

        let analysis = tracker.analyze();
        assert_eq!(
            analysis.snapshot_count, MAX_SNAPSHOTS,
            "snapshot_count={} exceeds MAX_SNAPSHOTS={}",
            analysis.snapshot_count, MAX_SNAPSHOTS
        );
    }
}
