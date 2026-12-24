//! Linux host memory-pressure sensor (`/proc/meminfo`, `/proc/vmstat`, and
//! `/proc/pressure/memory` PSI).
//!
//! All parsing functions are `cfg`-free so they compile and unit-test on every
//! platform; only the default `/proc/...` entry point is Linux-gated.

use crate::host_pressure::RawHostPressureSample;
use std::fs;
use std::path::Path;

/// Parsed fields from `/proc/meminfo` (all values converted to bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinuxMemInfo {
    pub mem_total_bytes: u64,
    pub mem_available_bytes: u64,
    pub swap_total_bytes: u64,
    pub swap_used_bytes: u64,
}

/// Parsed fields from `/proc/vmstat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinuxVmStat {
    /// Direct memory reclaim page steals (`pgsteal_direct`) — excludes benign
    /// background writeback I/O.
    pub pgsteal_direct: u64,
    /// Pages swapped out to swap (`pswpout`).
    pub pswpout: u64,
    /// Compressed swap-out events (`zswpout`), when zswap is enabled.
    pub zswpout: u64,
}

/// Parsed `avg10` memory stall percentages from `/proc/pressure/memory`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LinuxMemoryPsi {
    pub some_avg10: Option<f32>,
    pub full_avg10: Option<f32>,
}

/// Parse `/proc/meminfo` contents into byte totals.
///
/// Prefers `MemAvailable` (which already accounts for reclaimable page cache)
/// and falls back to `MemFree + Buffers + Cached` on legacy kernels without
/// `MemAvailable`.
#[must_use]
pub fn parse_proc_meminfo(content: &str) -> Option<LinuxMemInfo> {
    let mut mem_total_kb: Option<u64> = None;
    let mut mem_available_kb: Option<u64> = None;
    let mut mem_free_kb: u64 = 0;
    let mut buffers_kb: u64 = 0;
    let mut cached_kb: u64 = 0;
    let mut swap_total_kb: u64 = 0;
    let mut swap_free_kb: u64 = 0;

    for line in content.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(val_kb) = rest
            .split_whitespace()
            .next()
            .and_then(|tok| tok.parse::<u64>().ok())
        else {
            continue;
        };

        match key.trim() {
            "MemTotal" => mem_total_kb = Some(val_kb),
            "MemAvailable" => mem_available_kb = Some(val_kb),
            "MemFree" => mem_free_kb = val_kb,
            "Buffers" => buffers_kb = val_kb,
            "Cached" => cached_kb = val_kb,
            "SwapTotal" => swap_total_kb = val_kb,
            "SwapFree" => swap_free_kb = val_kb,
            _ => {}
        }
    }

    let mem_total_bytes = mem_total_kb?.saturating_mul(1024);
    let available_kb = mem_available_kb.unwrap_or_else(|| {
        mem_free_kb
            .saturating_add(buffers_kb)
            .saturating_add(cached_kb)
    });
    let mem_available_bytes = available_kb.saturating_mul(1024).min(mem_total_bytes);
    let swap_total_bytes = swap_total_kb.saturating_mul(1024);
    let swap_free_bytes = swap_free_kb.saturating_mul(1024);
    let swap_used_bytes = swap_total_bytes.saturating_sub(swap_free_bytes);

    Some(LinuxMemInfo {
        mem_total_bytes,
        mem_available_bytes,
        swap_total_bytes,
        swap_used_bytes,
    })
}

/// Parse `/proc/vmstat` contents for direct reclaim, swap-out, and zswap counters.
#[must_use]
pub fn parse_proc_vmstat(content: &str) -> LinuxVmStat {
    let mut stat = LinuxVmStat::default();
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else {
            continue;
        };
        let Some(value) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        match key {
            "pgsteal_direct" => stat.pgsteal_direct = value,
            "pswpout" => stat.pswpout = value,
            "zswpout" => stat.zswpout = value,
            _ => {}
        }
    }
    stat
}

/// Parse `/proc/pressure/memory` PSI contents for `some avg10` and `full avg10`.
#[must_use]
pub fn parse_proc_psi_memory(content: &str) -> LinuxMemoryPsi {
    let mut psi = LinuxMemoryPsi::default();
    for line in content.lines() {
        let mut parts = line.split_whitespace();
        let Some(kind) = parts.next() else {
            continue;
        };
        let avg10 = parts.find_map(|token| {
            token
                .strip_prefix("avg10=")
                .and_then(|v| v.parse::<f32>().ok())
                .filter(|v| v.is_finite() && *v >= 0.0)
        });
        match kind {
            "some" => psi.some_avg10 = avg10,
            "full" => psi.full_avg10 = avg10,
            _ => {}
        }
    }
    psi
}

/// Combine parsed Linux `/proc` snapshots into a [`RawHostPressureSample`].
#[must_use]
pub fn build_linux_pressure_sample(
    meminfo: LinuxMemInfo,
    vmstat: LinuxVmStat,
    psi: LinuxMemoryPsi,
) -> RawHostPressureSample {
    let phys_footprint_bytes = meminfo
        .mem_total_bytes
        .saturating_sub(meminfo.mem_available_bytes);
    RawHostPressureSample {
        total_memory_bytes: meminfo.mem_total_bytes,
        available_bytes: meminfo.mem_available_bytes,
        phys_footprint_bytes,
        swap_used_bytes: meminfo.swap_used_bytes,
        swap_total_bytes: meminfo.swap_total_bytes,
        cumulative_pageouts: vmstat.pgsteal_direct,
        cumulative_swapouts: vmstat.pswpout,
        cumulative_compressor_events: vmstat.zswpout,
        vm_pressure_level: None,
        psi_some_avg10: psi.some_avg10,
        psi_full_avg10: psi.full_avg10,
    }
}

/// Read Linux host memory pressure from arbitrary file paths (used by both the
/// live `/proc` reader and cross-platform fixture tests).
#[must_use]
pub fn read_linux_pressure_from_paths(
    meminfo_path: &Path,
    vmstat_path: &Path,
    psi_path: &Path,
) -> Option<RawHostPressureSample> {
    let meminfo_raw = fs::read_to_string(meminfo_path).ok()?;
    let meminfo = parse_proc_meminfo(&meminfo_raw)?;
    let vmstat = fs::read_to_string(vmstat_path)
        .ok()
        .map(|raw| parse_proc_vmstat(&raw))
        .unwrap_or_default();
    let psi = fs::read_to_string(psi_path)
        .ok()
        .map(|raw| parse_proc_psi_memory(&raw))
        .unwrap_or_default();
    Some(build_linux_pressure_sample(meminfo, vmstat, psi))
}

/// Live Linux collector reading `/proc/meminfo`, `/proc/vmstat`, and
/// `/proc/pressure/memory`.
#[cfg(target_os = "linux")]
#[must_use]
pub(crate) fn collect_raw_host_pressure_linux() -> Option<RawHostPressureSample> {
    read_linux_pressure_from_paths(
        Path::new("/proc/meminfo"),
        Path::new("/proc/vmstat"),
        Path::new("/proc/pressure/memory"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_meminfo_with_benign_file_cache_in_mem_available() {
        let raw = "\
MemTotal:       16777216 kB
MemFree:          524288 kB
MemAvailable:   10485760 kB
Buffers:         1048576 kB
Cached:          8912896 kB
SwapTotal:       4194304 kB
SwapFree:        4194304 kB
";
        let info = parse_proc_meminfo(raw).expect("valid meminfo");
        assert_eq!(info.mem_total_bytes, 16_777_216 * 1024);
        assert_eq!(info.mem_available_bytes, 10_485_760 * 1024);
        assert_eq!(info.swap_total_bytes, 4_194_304 * 1024);
        assert_eq!(info.swap_used_bytes, 0);
    }

    #[test]
    fn parses_meminfo_fallback_when_mem_available_absent() {
        let raw = "\
MemTotal:       8000 kB
MemFree:        1000 kB
Buffers:         500 kB
Cached:         2500 kB
SwapTotal:      2000 kB
SwapFree:       1500 kB
";
        let info = parse_proc_meminfo(raw).expect("valid fallback meminfo");
        assert_eq!(info.mem_available_bytes, 4000 * 1024);
        assert_eq!(info.swap_used_bytes, 500 * 1024);
    }

    #[test]
    fn rejects_meminfo_without_mem_total() {
        assert_eq!(parse_proc_meminfo("MemAvailable: 1000 kB\n"), None);
    }

    #[test]
    fn parses_vmstat_and_psi_and_ignores_malformed_lines() {
        let vmstat = parse_proc_vmstat(
            "\
nr_free_pages 12345
pgpgout 9999999
pgsteal_direct 42
pswpout 7
zswpout 19
malformed_line
",
        );
        // Benign block writeback (`pgpgout`) must NOT inflate `pgsteal_direct`.
        assert_eq!(vmstat.pgsteal_direct, 42);
        assert_eq!(vmstat.pswpout, 7);
        assert_eq!(vmstat.zswpout, 19);

        let psi = parse_proc_psi_memory(
            "\
some avg10=3.25 avg60=1.10 avg300=0.50 total=123456
full avg10=0.75 avg60=0.20 avg300=0.05 total=45678
",
        );
        assert_eq!(psi.some_avg10, Some(3.25));
        assert_eq!(psi.full_avg10, Some(0.75));
    }

    #[test]
    fn rejects_negative_or_nan_psi_values() {
        let psi = parse_proc_psi_memory(
            "\
some avg10=-1.5 avg60=0.0 avg300=0.0 total=0
full avg10=NaN avg60=0.0 avg300=0.0 total=0
",
        );
        assert_eq!(psi.some_avg10, None);
        assert_eq!(psi.full_avg10, None);
    }

    #[test]
    fn reads_synthetic_proc_fixture_files_gracefully_without_psi() {
        let dir = tempfile::tempdir().expect("tempdir");
        let meminfo = dir.path().join("meminfo");
        let vmstat = dir.path().join("vmstat");
        let missing_psi = dir.path().join("missing_psi");

        fs::write(&meminfo, "MemTotal: 10000 kB\nMemAvailable: 6000 kB\n").unwrap();
        fs::write(&vmstat, "pgsteal_direct 5\npswpout 0\n").unwrap();

        let sample = read_linux_pressure_from_paths(&meminfo, &vmstat, &missing_psi)
            .expect("must succeed even when PSI file is absent");
        assert_eq!(sample.total_memory_bytes, 10_000 * 1024);
        assert_eq!(sample.available_bytes, 6_000 * 1024);
        assert_eq!(sample.phys_footprint_bytes, 4_000 * 1024);
        assert_eq!(sample.cumulative_pageouts, 5);
        assert_eq!(sample.cumulative_swapouts, 0);
        assert_eq!(sample.psi_some_avg10, None);
        assert_eq!(sample.psi_full_avg10, None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn live_proc_reader_returns_valid_memory_bounds() {
        let sample = collect_raw_host_pressure_linux().expect("/proc/meminfo readable on Linux");
        assert!(sample.total_memory_bytes > 0);
        assert!(sample.available_bytes <= sample.total_memory_bytes);
        assert!(sample.phys_footprint_bytes <= sample.total_memory_bytes);
    }
}
