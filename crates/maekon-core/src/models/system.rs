use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub use super::agent_fleet::{
    AgentFleetRecord, AgentFleetSnapshot, AgentFleetTelemetryConfig, AgentRunnerKind,
    QueueWaitReason,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemMetrics {
    pub timestamp: DateTime<Utc>,
    pub cpu_usage: f32,
    pub memory_used: u64,
    pub memory_total: u64,
    pub disk_used: u64,
    pub disk_total: u64,
    pub network: Option<NetworkInfo>,
    #[serde(default)]
    pub typing_wpm: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PowerStatus {
    pub external_power_connected: Option<bool>,
    pub battery_percent: Option<f32>,
    #[serde(default)]
    pub low_battery: bool,
    #[serde(default)]
    pub battery_saver_active: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkInfo {
    pub upload_speed: u64,
    pub download_speed: u64,
    pub is_connected: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlertInfo {
    pub alert_type: AlertType,
    pub message: String,
    pub severity: f32,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AlertType {
    HighCpu,
    LowMemory,
    LowDisk,
    NetworkDisconnected,
}

/// Static system information for bug reports and diagnostics.
#[derive(Debug, Clone)]
pub struct StaticSystemInfo {
    pub os_version: String,
    pub cpu_count: usize,
    pub memory_total_bytes: u64,
    pub memory_available_bytes: u64,
    pub uptime_seconds: u64,
}

/// Host-level memory and swap pressure regime derived from kernel counters and
/// delta rates.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "snake_case")]
pub enum HostPressureRegime {
    /// Ample available headroom with zero swap-out and low page activity.
    #[default]
    Normal,
    /// Benign file-cache or quiet I/O activity without swap-out or kernel warning.
    QuietIo,
    /// Elevated memory pressure or warning VM level that is steady rather than thrashing.
    StableWarning,
    /// Active compressor or page-out churn indicating memory turbulence.
    Turbulent,
    /// Active swap-out or critical kernel memory pressure.
    Critical,
}

/// Cross-platform snapshot of host memory pressure and delta activity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct HostPressureSnapshot {
    /// Timestamp when this snapshot was sampled.
    pub timestamp: Option<DateTime<Utc>>,
    /// Fraction of physical memory immediately available or reclaimable in `[0.0, 1.0]`.
    pub available_ratio: f32,
    /// Reclaimable/available headroom in bytes.
    pub available_bytes: u64,
    /// Total physical memory in bytes.
    pub total_memory_bytes: u64,
    /// Physical footprint or active used memory in bytes.
    pub phys_footprint_bytes: u64,
    /// Swap space currently in use in bytes.
    pub swap_used_bytes: u64,
    /// Total configured swap space in bytes.
    pub swap_total_bytes: u64,
    /// Incremental page-outs observed since the previous sample (0 on clock-jump reset).
    pub pageout_delta: u64,
    /// Incremental swap-outs observed since the previous sample (0 on clock-jump reset).
    pub swapout_delta: u64,
    /// Incremental compressor activity observed since the previous sample (0 on clock-jump reset).
    pub compressor_delta: u64,
    /// Kernel VM pressure level when exposed by the OS (e.g. macOS 1=Normal, 2=Warning, 4=Critical).
    pub vm_pressure_level: Option<u32>,
    /// Linux PSI `some avg10` memory stall percentage when available.
    pub psi_some_avg10: Option<f32>,
    /// Linux PSI `full avg10` memory stall percentage when available.
    pub psi_full_avg10: Option<f32>,
    /// True when a sleep/wake or backward wall-clock jump reset counter baselines on this sample.
    pub clock_jump_reset: bool,
    /// Classified host pressure regime.
    pub regime: HostPressureRegime,
}

/// Aggregated resource footprint rolled up to a root application or process-tree leader.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProcessTreeFootprint {
    /// PID of the tree leader / root application process.
    pub root_pid: u32,
    /// Privacy-masked name of the root process.
    pub root_name: String,
    /// Privacy-masked command line or executable summary of the root process.
    pub root_command: Option<String>,
    /// Number of descendant processes rolled into this leader (excluding the root itself).
    pub descendant_count: u32,
    /// Aggregated physical footprint in bytes (falls back to RSS where unavailable).
    pub phys_footprint_bytes: u64,
    /// Aggregated resident set size in bytes.
    pub rss_bytes: u64,
    /// Aggregated CPU usage percentage across the root and its descendants.
    pub cpu_usage: f32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_pressure_regime_default_and_ordering() {
        assert_eq!(HostPressureRegime::default(), HostPressureRegime::Normal);
        assert!(HostPressureRegime::Normal < HostPressureRegime::QuietIo);
        assert!(HostPressureRegime::QuietIo < HostPressureRegime::StableWarning);
        assert!(HostPressureRegime::StableWarning < HostPressureRegime::Turbulent);
        assert!(HostPressureRegime::Turbulent < HostPressureRegime::Critical);
    }

    #[test]
    fn host_pressure_snapshot_serde_default_compatibility() {
        let parsed: HostPressureSnapshot =
            serde_json::from_str("{}").expect("empty JSON must deserialize via serde(default)");
        assert_eq!(parsed, HostPressureSnapshot::default());
        assert_eq!(parsed.regime, HostPressureRegime::Normal);
        assert!(!parsed.clock_jump_reset);
        assert_eq!(parsed.pageout_delta, 0);
        assert_eq!(parsed.swapout_delta, 0);
        assert_eq!(parsed.compressor_delta, 0);
    }

    #[test]
    fn process_tree_footprint_serde_roundtrip() {
        let sample = ProcessTreeFootprint {
            root_pid: 4242,
            root_name: "Code Helper".to_string(),
            root_command: Some(
                "/Users/[USER]/Applications/Code.app/Contents/MacOS/Electron".into(),
            ),
            descendant_count: 7,
            phys_footprint_bytes: 512 * 1024 * 1024,
            rss_bytes: 640 * 1024 * 1024,
            cpu_usage: 18.5,
        };
        let encoded = serde_json::to_string(&sample).expect("serialize footprint");
        let decoded: ProcessTreeFootprint =
            serde_json::from_str(&encoded).expect("deserialize footprint");
        assert_eq!(decoded, sample);
    }
}
