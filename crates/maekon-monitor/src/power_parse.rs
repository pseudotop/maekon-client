//! Cfg-free parsing of macOS `pmset -g batt` output into a `PowerStatus`.
//!
//! `/usr/bin/pmset` only exists on macOS, but turning its text report into the
//! cross-platform `PowerStatus` model — detecting the power source, the battery
//! percentage, and the low-battery / battery-saver derivation — is pure string
//! logic. Extracting it here (no `#[cfg]`, no subprocess) makes it unit-testable
//! on any OS (#5138), so a regression in the AC/battery detection or the 20%
//! low-battery threshold is caught by the ordinary test run, not only on a macOS
//! runner. Sibling of `active_window_parse` (the osascript parser, #5126).

// Called by the macOS power adapter (`super::macos`) plus the tests below; it has
// no non-test caller on other targets.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use maekon_core::models::system::PowerStatus;
use std::time::Duration;

/// Low-battery threshold (percent, inclusive) used to derive
/// `low_battery` / `battery_saver_active`.
const LOW_BATTERY_PERCENT: f32 = 20.0;

/// Extracted fields from one IOKit power-source description dictionary.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawPowerSourceEntry {
    /// `kIOPSPowerSourceStateKey` (`"Power Source State"`), e.g. `"AC Power"` or `"Battery Power"`.
    pub(crate) power_source_state: Option<String>,
    /// `kIOPSCurrentCapacityKey` (`"Current Capacity"`).
    pub(crate) current_capacity: Option<f64>,
    /// `kIOPSMaxCapacityKey` (`"Max Capacity"`).
    pub(crate) max_capacity: Option<f64>,
    /// `kIOPSIsPresentKey` (`"Is Present"`).
    pub(crate) is_present: Option<bool>,
    /// `kIOPSTypeKey` (`"Type"`), e.g. `"InternalBattery"` or `"UPS"`.
    pub(crate) source_type: Option<String>,
}

/// Outcome of interpreting a native macOS IOKit power-sources snapshot.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum NativePowerDecision {
    /// Native IOKit data resolved the power status without forking `pmset`.
    Resolved(PowerStatus),
    /// Native IOKit returned null or an empty power-source array (e.g. a VM
    /// without a virtual SMC battery); fall back to `pmset -g batt`.
    FallbackToPmset,
}

/// Clamp a raw CoreGraphics `CGEventSourceSecondsSinceLastEventType` value into
/// a non-negative `Duration`. Non-finite values (`NaN`, `±inf`) yield `None`;
/// negative values (clock jitter) clamp to `Duration::ZERO`.
pub(crate) fn clamp_idle_duration(seconds: f64) -> Option<Duration> {
    if !seconds.is_finite() {
        return None;
    }
    if seconds <= 0.0 {
        return Some(Duration::ZERO);
    }
    Duration::try_from_secs_f64(seconds).ok()
}

fn parse_power_source_external_flag(label: &str) -> Option<bool> {
    let lower = label.trim().to_ascii_lowercase();
    if lower.contains("ac power") {
        Some(true)
    } else if lower.contains("battery power") || lower.contains("ups power") {
        Some(false)
    } else {
        None
    }
}

fn entry_battery_percent(entry: &RawPowerSourceEntry) -> Option<f32> {
    let current = entry.current_capacity?;
    if !current.is_finite() || current < 0.0 {
        return None;
    }
    match entry.max_capacity {
        Some(max) if max.is_finite() && max > 0.0 => {
            Some(((current / max) * 100.0).clamp(0.0, 100.0) as f32)
        }
        None if current <= 100.0 => Some(current.clamp(0.0, 100.0) as f32),
        _ => None,
    }
}

/// Interpret raw IOKit power-source dictionaries into a `PowerStatus`, or request
/// a fallback to `pmset -g batt` when IOKit returned null or an empty array.
///
/// Pure, `cfg`-free logic so macOS IOKit interpretation and fallback edge cases
/// are unit-tested on Linux and Windows CI too.
pub(crate) fn interpret_iokit_power_sources(
    providing_type: Option<&str>,
    entries: Option<&[RawPowerSourceEntry]>,
) -> NativePowerDecision {
    let Some(entries) = entries else {
        return NativePowerDecision::FallbackToPmset;
    };
    if entries.is_empty() {
        return NativePowerDecision::FallbackToPmset;
    }

    let external_power_connected = providing_type
        .and_then(parse_power_source_external_flag)
        .or_else(|| {
            entries.iter().find_map(|entry| {
                entry
                    .power_source_state
                    .as_deref()
                    .and_then(parse_power_source_external_flag)
            })
        });

    let preferred_internal = entries.iter().find(|entry| {
        entry.is_present != Some(false)
            && entry
                .source_type
                .as_deref()
                .is_some_and(|t| t.eq_ignore_ascii_case("InternalBattery"))
            && entry_battery_percent(entry).is_some()
    });
    let battery_percent = preferred_internal
        .and_then(entry_battery_percent)
        .or_else(|| {
            entries
                .iter()
                .filter(|entry| entry.is_present != Some(false))
                .find_map(entry_battery_percent)
        });

    let low_battery = battery_percent.is_some_and(|percent| percent <= LOW_BATTERY_PERCENT);
    NativePowerDecision::Resolved(PowerStatus {
        external_power_connected,
        battery_percent,
        low_battery,
        battery_saver_active: external_power_connected == Some(false) && low_battery,
    })
}

/// Parse `pmset -g batt` stdout into a `PowerStatus`.
///
/// Power source comes from the `'AC Power'` / `'Battery Power'` marker (case
/// insensitive); the battery percentage is the first whitespace/`;`/`\t`-
/// delimited token ending in `%`. `battery_saver_active` is true only when the
/// machine is on battery AND at/below [`LOW_BATTERY_PERCENT`] — a desktop (no
/// battery line, on AC) is therefore reported as safe.
pub(crate) fn parse_pmset_batt_output(output: &str) -> PowerStatus {
    let lower = output.to_ascii_lowercase();
    let external_power_connected = if lower.contains("'ac power'") {
        Some(true)
    } else if lower.contains("'battery power'") {
        Some(false)
    } else {
        None
    };
    let battery_percent = output
        .split(|c: char| c.is_whitespace() || c == ';' || c == '\t')
        .find_map(|token| {
            token
                .trim()
                .strip_suffix('%')
                .and_then(|value| value.parse::<f32>().ok())
        });
    let low_battery = battery_percent.is_some_and(|percent| percent <= LOW_BATTERY_PERCENT);

    PowerStatus {
        external_power_connected,
        battery_percent,
        low_battery,
        battery_saver_active: external_power_connected == Some(false) && low_battery,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn battery_entry(
        state: Option<&str>,
        current: Option<f64>,
        max: Option<f64>,
        present: Option<bool>,
        source_type: Option<&str>,
    ) -> RawPowerSourceEntry {
        RawPowerSourceEntry {
            power_source_state: state.map(str::to_string),
            current_capacity: current,
            max_capacity: max,
            is_present: present,
            source_type: source_type.map(str::to_string),
        }
    }

    #[test]
    fn iokit_null_or_empty_array_falls_back_to_pmset() {
        assert_eq!(
            interpret_iokit_power_sources(None, None),
            NativePowerDecision::FallbackToPmset,
            "null IOKit blob/list must fall back to pmset"
        );
        assert_eq!(
            interpret_iokit_power_sources(Some("AC Power"), Some(&[])),
            NativePowerDecision::FallbackToPmset,
            "empty IOKit power-source array (e.g. VM without virtual SMC battery) must fall back to pmset"
        );
    }

    #[test]
    fn iokit_battery_power_at_and_above_low_threshold() {
        let at_20 = [battery_entry(
            Some("Battery Power"),
            Some(20.0),
            Some(100.0),
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("Battery Power"), Some(&at_20)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(false),
                battery_percent: Some(20.0),
                low_battery: true,
                battery_saver_active: true,
            })
        );

        let at_21 = [battery_entry(
            Some("Battery Power"),
            Some(21.0),
            Some(100.0),
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("Battery Power"), Some(&at_21)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(false),
                battery_percent: Some(21.0),
                low_battery: false,
                battery_saver_active: false,
            })
        );
    }

    #[test]
    fn iokit_ac_power_with_low_battery_does_not_activate_battery_saver() {
        let entries = [battery_entry(
            Some("AC Power"),
            Some(500.0),
            Some(5000.0),
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("AC Power"), Some(&entries)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(true),
                battery_percent: Some(10.0),
                low_battery: true,
                battery_saver_active: false,
            })
        );
    }

    #[test]
    fn iokit_skips_absent_battery_and_prefers_internal_battery() {
        let entries = [
            battery_entry(
                Some("Battery Power"),
                Some(5.0),
                Some(100.0),
                Some(false),
                Some("InternalBattery"),
            ),
            battery_entry(
                Some("Battery Power"),
                Some(80.0),
                Some(100.0),
                Some(true),
                Some("UPS"),
            ),
            battery_entry(
                Some("Battery Power"),
                Some(42.0),
                Some(100.0),
                Some(true),
                Some("InternalBattery"),
            ),
        ];
        let NativePowerDecision::Resolved(status) =
            interpret_iokit_power_sources(None, Some(&entries))
        else {
            panic!("expected Resolved decision");
        };
        assert_eq!(status.external_power_connected, Some(false));
        assert_eq!(status.battery_percent, Some(42.0));
        assert!(!status.low_battery);
        assert!(!status.battery_saver_active);
    }

    #[test]
    fn iokit_invalid_max_capacity_returns_unknown_percent_without_nan() {
        let entries = [battery_entry(
            Some("AC Power"),
            Some(50.0),
            Some(0.0),
            Some(true),
            Some("InternalBattery"),
        )];
        let NativePowerDecision::Resolved(status) =
            interpret_iokit_power_sources(Some("AC Power"), Some(&entries))
        else {
            panic!("expected Resolved decision");
        };
        assert_eq!(status.external_power_connected, Some(true));
        assert_eq!(status.battery_percent, None);
        assert!(!status.low_battery);
    }

    #[test]
    fn iokit_capacity_boundaries_negative_zero_non_finite_and_missing_max() {
        // Negative current_capacity must be rejected (kills `|| -> &&` and `< -> ==`).
        let negative = [battery_entry(
            Some("Battery Power"),
            Some(-5.0),
            Some(100.0),
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("Battery Power"), Some(&negative)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(false),
                battery_percent: None,
                low_battery: false,
                battery_saver_active: false,
            })
        );

        // Non-finite current_capacity must be rejected.
        let infinite = [battery_entry(
            Some("Battery Power"),
            Some(f64::INFINITY),
            Some(100.0),
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("Battery Power"), Some(&infinite)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(false),
                battery_percent: None,
                low_battery: false,
                battery_saver_active: false,
            })
        );

        // Exact 0% discharged battery must still be accepted as Some(0.0) (kills `< -> <=`).
        let empty_batt = [battery_entry(
            Some("Battery Power"),
            Some(0.0),
            Some(100.0),
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("Battery Power"), Some(&empty_batt)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(false),
                battery_percent: Some(0.0),
                low_battery: true,
                battery_saver_active: true,
            })
        );

        // Missing max_capacity accepts 0..=100 directly and rejects >100 raw mAh values.
        let pct_65 = [battery_entry(
            Some("Battery Power"),
            Some(65.0),
            None,
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("Battery Power"), Some(&pct_65)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(false),
                battery_percent: Some(65.0),
                low_battery: false,
                battery_saver_active: false,
            })
        );

        let pct_100 = [battery_entry(
            Some("AC Power"),
            Some(100.0),
            None,
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("AC Power"), Some(&pct_100)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(true),
                battery_percent: Some(100.0),
                low_battery: false,
                battery_saver_active: false,
            })
        );

        let raw_mah_no_max = [battery_entry(
            Some("AC Power"),
            Some(150.0),
            None,
            Some(true),
            Some("InternalBattery"),
        )];
        assert_eq!(
            interpret_iokit_power_sources(Some("AC Power"), Some(&raw_mah_no_max)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(true),
                battery_percent: None,
                low_battery: false,
                battery_saver_active: false,
            })
        );
    }

    #[test]
    fn iokit_fallback_without_internal_battery_skips_absent_ups() {
        // Exercises the non-InternalBattery fallback filter (`is_present != Some(false)`).
        let entries = [
            battery_entry(
                Some("UPS Power"),
                Some(5.0),
                Some(100.0),
                Some(false),
                Some("UPS"),
            ),
            battery_entry(
                Some("UPS Power"),
                Some(77.0),
                Some(100.0),
                Some(true),
                Some("UPS"),
            ),
        ];
        assert_eq!(
            interpret_iokit_power_sources(Some("UPS Power"), Some(&entries)),
            NativePowerDecision::Resolved(PowerStatus {
                external_power_connected: Some(false),
                battery_percent: Some(77.0),
                low_battery: false,
                battery_saver_active: false,
            })
        );
    }

    #[test]
    fn clamp_idle_duration_handles_negative_zero_positive_and_non_finite() {
        assert_eq!(clamp_idle_duration(-4.2), Some(Duration::ZERO));
        assert_eq!(clamp_idle_duration(0.0), Some(Duration::ZERO));
        assert_eq!(
            clamp_idle_duration(12.5),
            Some(Duration::from_millis(12_500))
        );
        assert_eq!(clamp_idle_duration(f64::NAN), None);
        assert_eq!(clamp_idle_duration(f64::INFINITY), None);
        assert_eq!(clamp_idle_duration(f64::NEG_INFINITY), None);
    }

    #[test]
    fn parses_low_battery_pmset_output_as_battery_saver_active() {
        let status = parse_pmset_batt_output(
            "Now drawing from 'Battery Power'\n\
             -InternalBattery-0 (id=1234567)\t15%; discharging; 1:02 remaining present: true\n",
        );
        assert_eq!(status.external_power_connected, Some(false));
        assert_eq!(status.battery_percent, Some(15.0));
        assert!(status.low_battery);
        assert!(status.battery_saver_active);
    }

    #[test]
    fn parses_ac_pmset_output_as_not_battery_saver_active() {
        let status = parse_pmset_batt_output(
            "Now drawing from 'AC Power'\n\
             -InternalBattery-0 (id=1234567)\t100%; charged; 0:00 remaining present: true\n",
        );
        assert_eq!(status.external_power_connected, Some(true));
        assert_eq!(status.battery_percent, Some(100.0));
        assert!(!status.low_battery);
        assert!(!status.battery_saver_active);
    }

    #[test]
    fn parses_desktop_pmset_output_as_unknown_but_safe() {
        let status = parse_pmset_batt_output("Now drawing from 'AC Power'\n");
        assert_eq!(status.external_power_connected, Some(true));
        assert_eq!(status.battery_percent, None);
        assert!(!status.low_battery);
        assert!(!status.battery_saver_active);
    }

    #[test]
    fn empty_output_is_all_unknown_and_safe() {
        let status = parse_pmset_batt_output("");
        assert_eq!(status.external_power_connected, None);
        assert_eq!(status.battery_percent, None);
        assert!(!status.low_battery);
        assert!(!status.battery_saver_active);
    }

    #[test]
    fn low_battery_threshold_is_inclusive_at_20() {
        // 20% is low (<=), 21% is not. Boundary guards the derivation.
        let at = parse_pmset_batt_output("Now drawing from 'Battery Power'\n 20%; discharging\n");
        assert!(
            at.low_battery,
            "20% must count as low (threshold inclusive)"
        );
        assert!(at.battery_saver_active);

        let above =
            parse_pmset_batt_output("Now drawing from 'Battery Power'\n 21%; discharging\n");
        assert!(!above.low_battery, "21% must NOT be low");
        assert!(!above.battery_saver_active);
    }

    #[test]
    fn low_battery_on_ac_is_not_battery_saver() {
        // On AC at a low percentage, the saver is NOT engaged (it keys on being
        // on battery), but low_battery still reflects the charge level.
        let status = parse_pmset_batt_output("Now drawing from 'AC Power'\n 10%; charging\n");
        assert_eq!(status.external_power_connected, Some(true));
        assert!(status.low_battery);
        assert!(
            !status.battery_saver_active,
            "battery saver requires being on battery, not just low"
        );
    }

    #[test]
    fn takes_the_first_percentage_token() {
        // The first %-suffixed token wins (the battery charge precedes any other).
        let status = parse_pmset_batt_output(
            "Now drawing from 'Battery Power'\n 42%; discharging; health 87%\n",
        );
        assert_eq!(status.battery_percent, Some(42.0));
    }
}
