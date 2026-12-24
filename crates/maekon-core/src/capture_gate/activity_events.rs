//! Activity metadata event privacy gates decoupled from `vision.capture_enabled`
//! (ADR-037, #14100).
//!
//! Separates lightweight activity metadata events (foreground app/window switches,
//! process snapshots, aggregated input counts, clipboard metadata, file-access
//! metadata) from screen pixel capture, OCR, dashcam thumbnails, and accessibility
//! tree extraction (`capture_permitted_now`).
//!
//! # Consent Top-Authority Invariant (`CONS-PC02`)
//!
//! Enterprise policy (`managed.json` locking `vision.capture_enabled = false` or
//! `features.activity_events = "allowed_with_user_consent"`) can never turn event
//! collection on without explicit user consent. Every event category requires
//! `ConsentStatus::Valid` (so `ConsentManager::effective_permissions()` is live)
//! plus its matching `ConsentPermissions` field, and still obeys `!privacy_mode`,
//! `active_hours`, `tracking_schedule`, `!capture_paused`, and optional
//! `pause_on_battery_saver`.

use chrono::{DateTime, Local};

use crate::config::AppConfig;
use crate::consent::ConsentPermissions;

/// Returns `true` when the user has granted any foreground window/app activity
/// consent (`screen_capture`, `app_usage_analytics`, or `window_title_collection`).
///
/// Window titles remain protected by their own-field gate
/// (`consent.window_title_collection`) inside the monitor loop: granting only
/// `app_usage_analytics` (or legacy `screen_capture`) records app switches with
/// an empty redacted window title.
#[must_use]
pub const fn has_foreground_activity_consent(consent: &ConsentPermissions) -> bool {
    consent.screen_capture || consent.app_usage_analytics || consent.window_title_collection
}

/// Returns `true` when the user has granted at least one activity metadata event
/// permission (foreground app/window switches or background process, input,
/// clipboard, or file-access snapshots).
///
/// Non-activity permissions (`telemetry`, `microphone`, `ocr_processing`,
/// `activity_pattern_learning`, `cross_device_sync`, `full_text_extraction`,
/// `memory_graph_*`, `memory_vault_mirror`, `unredacted_external_ocr`) never
/// authorize activity event collection.
#[must_use]
pub const fn has_any_activity_event_consent(consent: &ConsentPermissions) -> bool {
    has_foreground_activity_consent(consent)
        || consent.process_monitoring
        || consent.input_activity
        || consent.clipboard_monitoring
        || consent.file_access_monitoring
}

/// Foreground app/window switch metadata gate (`Event::Window`, `Event::Context`).
///
/// Uses `cfg.monitor.activity_events_enabled` (controllable via `managed.json`
/// `features.activity_events`) instead of `cfg.vision.capture_enabled`, so an
/// enterprise fleet that locks `vision.capture_enabled = false` continues to
/// record consented app/window switch events while collecting zero screen pixels.
#[must_use]
pub fn foreground_activity_permitted_now(
    cfg: &AppConfig,
    consent: &ConsentPermissions,
    capture_paused: bool,
    now: DateTime<Local>,
) -> bool {
    super::capture_permitted_now_inner(
        cfg,
        cfg.monitor.activity_events_enabled,
        has_foreground_activity_consent(consent),
        capture_paused,
        now,
    )
}

/// Foreground app/window switch metadata gate with the optional battery-saver veto.
#[must_use]
pub fn foreground_activity_permitted_now_with_power(
    cfg: &AppConfig,
    consent: &ConsentPermissions,
    capture_paused: bool,
    battery_saver_active: bool,
    now: DateTime<Local>,
) -> bool {
    foreground_activity_permitted_now(cfg, consent, capture_paused, now)
        && !(cfg.schedule.pause_on_battery_saver && battery_saver_active)
}

/// Composite activity-event schedule/pause/consent envelope for background event
/// snapshot and aggregation loops (`events.rs`, `system.rs`).
///
/// Individual sub-collectors (`process_monitoring`, `input_activity`,
/// `clipboard_monitoring`, `file_access_monitoring`) still enforce their
/// dedicated own-field consent checks after this envelope passes.
#[must_use]
pub fn activity_events_permitted_now(
    cfg: &AppConfig,
    consent: &ConsentPermissions,
    capture_paused: bool,
    now: DateTime<Local>,
) -> bool {
    super::capture_permitted_now_inner(
        cfg,
        cfg.monitor.activity_events_enabled,
        has_any_activity_event_consent(consent),
        capture_paused,
        now,
    )
}

/// Composite activity-event envelope with the optional battery-saver veto.
#[must_use]
pub fn activity_events_permitted_now_with_power(
    cfg: &AppConfig,
    consent: &ConsentPermissions,
    capture_paused: bool,
    battery_saver_active: bool,
    now: DateTime<Local>,
) -> bool {
    activity_events_permitted_now(cfg, consent, capture_paused, now)
        && !(cfg.schedule.pause_on_battery_saver && battery_saver_active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture_gate::{capture_permitted_now, capture_permitted_now_with_power};
    use crate::config::{
        ManagedConfig, ManagedFeaturePin, ManagedFeaturePins, ManagedVision, MonitorConfig,
        TrackingScheduleConfig, TrackingWindow, Weekday,
    };
    use chrono::{NaiveDate, TimeZone};

    fn monday_10am() -> DateTime<Local> {
        let naive = NaiveDate::from_ymd_opt(2026, 12, 14)
            .unwrap()
            .and_hms_opt(10, 0, 0)
            .unwrap();
        Local.from_local_datetime(&naive).earliest().unwrap()
    }

    fn locked_screen_capture_off_cfg() -> AppConfig {
        let managed = ManagedConfig {
            vision: ManagedVision {
                capture_enabled: Some(false),
            },
            ..Default::default()
        };
        let mut cfg = AppConfig::default_config();
        managed.apply(&mut cfg);
        cfg
    }

    #[test]
    fn monitor_config_serde_defaults_activity_events_enabled_to_true() {
        let parsed: MonitorConfig = serde_json::from_str("{}").unwrap();
        assert!(parsed.activity_events_enabled);
        assert!(AppConfig::default_config().monitor.activity_events_enabled);
    }

    #[test]
    fn foreground_and_any_activity_consent_check_each_permission_without_borrowing() {
        let non_activity_only = ConsentPermissions {
            ocr_processing: true,
            telemetry: true,
            activity_pattern_learning: true,
            cross_device_sync: true,
            full_text_extraction: true,
            memory_graph_enrichment: true,
            microphone: true,
            unredacted_external_ocr: true,
            memory_graph_retrieval_ranking: true,
            memory_vault_mirror: true,
            ..Default::default()
        };
        assert!(!has_foreground_activity_consent(&non_activity_only));
        assert!(!has_any_activity_event_consent(&non_activity_only));

        for foreground_case in [
            ConsentPermissions {
                screen_capture: true,
                ..Default::default()
            },
            ConsentPermissions {
                app_usage_analytics: true,
                ..Default::default()
            },
            ConsentPermissions {
                window_title_collection: true,
                ..Default::default()
            },
        ] {
            assert!(has_foreground_activity_consent(&foreground_case));
            assert!(has_any_activity_event_consent(&foreground_case));
        }

        for snapshot_only_case in [
            ConsentPermissions {
                process_monitoring: true,
                ..Default::default()
            },
            ConsentPermissions {
                input_activity: true,
                ..Default::default()
            },
            ConsentPermissions {
                clipboard_monitoring: true,
                ..Default::default()
            },
            ConsentPermissions {
                file_access_monitoring: true,
                ..Default::default()
            },
        ] {
            assert!(!has_foreground_activity_consent(&snapshot_only_case));
            assert!(has_any_activity_event_consent(&snapshot_only_case));
        }
    }

    #[test]
    fn locked_screen_capture_off_permits_consented_events_while_blocking_pixels() {
        let now = monday_10am();
        let cfg = locked_screen_capture_off_cfg();
        assert!(!cfg.vision.capture_enabled);

        // CONS-PC02: without user consent, locking vision.capture_enabled=false permits nothing.
        let no_consent = ConsentPermissions::default();
        assert!(!capture_permitted_now(&cfg, &no_consent, false, now));
        assert!(!foreground_activity_permitted_now(
            &cfg,
            &no_consent,
            false,
            now
        ));
        assert!(!activity_events_permitted_now(
            &cfg,
            &no_consent,
            false,
            now
        ));

        // Employee grants foreground app/window consent while leaving screen_capture=false.
        let event_only_consent = ConsentPermissions {
            screen_capture: false,
            app_usage_analytics: true,
            window_title_collection: true,
            ..Default::default()
        };
        assert!(!capture_permitted_now(
            &cfg,
            &event_only_consent,
            false,
            now
        ));
        assert!(!capture_permitted_now_with_power(
            &cfg,
            &event_only_consent,
            false,
            false,
            now
        ));
        assert!(foreground_activity_permitted_now(
            &cfg,
            &event_only_consent,
            false,
            now
        ));
        assert!(activity_events_permitted_now(
            &cfg,
            &event_only_consent,
            false,
            now
        ));

        // Snapshot-only consent (e.g. process_monitoring) opens activity_events_permitted_now
        // for events.rs without opening foreground_activity_permitted_now for monitor.rs.
        let process_only = ConsentPermissions {
            process_monitoring: true,
            ..Default::default()
        };
        assert!(!foreground_activity_permitted_now(
            &cfg,
            &process_only,
            false,
            now
        ));
        assert!(activity_events_permitted_now(
            &cfg,
            &process_only,
            false,
            now
        ));
    }

    #[test]
    fn activity_event_gates_enforce_feature_pin_privacy_schedule_pause_and_battery() {
        let now = monday_10am();
        let consent = ConsentPermissions {
            app_usage_analytics: true,
            process_monitoring: true,
            ..Default::default()
        };
        let base = locked_screen_capture_off_cfg();

        // 1. Managed features.activity_events = disabled shuts down both gates.
        let mut disabled_events = base.clone();
        ManagedConfig {
            features: ManagedFeaturePins {
                activity_events: Some(ManagedFeaturePin::Disabled),
                ..Default::default()
            },
            ..Default::default()
        }
        .apply(&mut disabled_events);
        assert!(!foreground_activity_permitted_now(
            &disabled_events,
            &consent,
            false,
            now
        ));
        assert!(!activity_events_permitted_now(
            &disabled_events,
            &consent,
            false,
            now
        ));

        // 2. Privacy mode, user pause, active_hours, and tracking_schedule all veto both gates.
        let mut privacy_on = base.clone();
        privacy_on.vision.privacy_mode = true;
        assert!(!foreground_activity_permitted_now(
            &privacy_on,
            &consent,
            false,
            now
        ));
        assert!(!activity_events_permitted_now(
            &privacy_on,
            &consent,
            false,
            now
        ));

        assert!(!foreground_activity_permitted_now(
            &base, &consent, true, now
        ));
        assert!(!activity_events_permitted_now(&base, &consent, true, now));

        let mut outside_hours = base.clone();
        outside_hours.schedule.active_hours_enabled = true;
        outside_hours.schedule.active_start_hour = 13;
        outside_hours.schedule.active_end_hour = 17;
        outside_hours.schedule.active_days = vec![Weekday::Mon];
        assert!(!foreground_activity_permitted_now(
            &outside_hours,
            &consent,
            false,
            now
        ));
        assert!(!activity_events_permitted_now(
            &outside_hours,
            &consent,
            false,
            now
        ));

        let mut outside_ts = base.clone();
        outside_ts.tracking_schedule = TrackingScheduleConfig {
            enabled: true,
            timezone: "Local".to_string(),
            windows: vec![TrackingWindow {
                start: "14:00".to_string(),
                end: "18:00".to_string(),
                days_of_week: vec![Weekday::Mon],
                label: "afternoon".to_string(),
            }],
        };
        assert!(!foreground_activity_permitted_now(
            &outside_ts,
            &consent,
            false,
            now
        ));
        assert!(!activity_events_permitted_now(
            &outside_ts,
            &consent,
            false,
            now
        ));

        // 3. Battery-saver 2x2 truth table on both *_with_power variants.
        for (pause_on_saver, saver_active, expected) in [
            (false, false, true),
            (false, true, true),
            (true, false, true),
            (true, true, false),
        ] {
            let mut power_cfg = base.clone();
            power_cfg.schedule.pause_on_battery_saver = pause_on_saver;
            assert_eq!(
                foreground_activity_permitted_now_with_power(
                    &power_cfg,
                    &consent,
                    false,
                    saver_active,
                    now
                ),
                expected
            );
            assert_eq!(
                activity_events_permitted_now_with_power(
                    &power_cfg,
                    &consent,
                    false,
                    saver_active,
                    now
                ),
                expected
            );
        }
    }
}
