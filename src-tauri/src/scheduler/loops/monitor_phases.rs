mod change_source;
mod context_ocr;
pub(in crate::scheduler::loops) use change_source::MonitorChangeSource;
pub(in crate::scheduler) use change_source::ScreenChangeRuntime;
use chrono::Utc;
pub(super) use context_ocr::ContextOcr;
use maekon_core::config::{AppConfig, PrivacyConfig};
use maekon_core::models::context::{UserContext, WindowBounds};
use maekon_core::models::focused_element::{AccessibilityElement, FocusedElementInfo};
use maekon_core::models::frame::OcrRegion;
use maekon_core::models::gui_activity::GuiActivitySummary;
use maekon_core::ports::monitor::ActivityMonitor;
use maekon_core::ports::vision::{CaptureAccess, CapturePermit, ContextOcrSample};
use maekon_core::ports::vision::{CapturePauseState, FrameProcessor};
use maekon_vision::ring_buffer::{CaptureRingBuffer, RingFrame};
use std::time::{Duration, Instant};
// Normal ZIP/HMAC dependencies enable digest's public zeroize re-export.
use sha2::digest::zeroize::Zeroize;

use crate::scheduler::gui_pipeline::GuiPipelineState;

pub(super) fn clear_capture_pixels(
    frame: &mut Option<(Vec<u8>, u32, u32)>,
    regions: &mut Vec<OcrRegion>,
) {
    if let Some((mut pixels, _, _)) = frame.take() {
        pixels.zeroize();
    }
    for region in regions.iter_mut() {
        region.text.zeroize();
    }
    regions.clear();
}

/// Bind retained monitor content to the shared pause generation, including ABA.
/// This is a cache veto, not capture permission or cancellation of in-flight work.
#[derive(Default)]
pub(super) struct CaptureCacheEpoch(Option<u64>);

#[derive(Clone, Copy)]
pub(super) struct CaptureCacheDecision {
    pub(super) preserve: bool,
    pub(super) proceed: bool,
    pub(super) pause_epoch: Option<u64>,
}

impl CaptureCacheEpoch {
    pub(super) fn observe(
        &mut self,
        allowed: bool,
        pause: &CapturePauseState,
    ) -> CaptureCacheDecision {
        let current = pause.snapshot().ok().filter(|_| allowed);
        let preserve = current.is_some() && self.0 == current;
        self.0 = current;
        CaptureCacheDecision {
            preserve,
            proceed: current.is_some(),
            pause_epoch: current,
        }
    }
}

/// Retire closed or superseded cache before any next-tick consumer runs.
/// A fresh open epoch may proceed after cleanup; an unavailable epoch may not.
pub(super) fn discard_closed_capture_cache(
    decision: CaptureCacheDecision,
    ring: &CaptureRingBuffer,
    frame: &mut Option<(Vec<u8>, u32, u32)>,
    regions: &mut Vec<OcrRegion>,
    focused: &mut Option<FocusedElementInfo>,
    summary: &mut Option<GuiActivitySummary>,
    gui: Option<&mut GuiPipelineState>,
) -> bool {
    if decision.preserve {
        return false;
    }
    ring.clear();
    clear_capture_pixels(frame, regions);
    if let Some(mut element) = focused.take() {
        if let Some(label) = element.label.as_mut() {
            label.zeroize();
        }
        if let Some(text) = element.extracted_text.as_mut() {
            text.zeroize();
        }
    }
    *summary = None;
    if let Some(state) = gui {
        // Discard the accumulator result instead of publishing it after resume.
        let _ = state.aggregator.flush();
        state.uncertain_queue.clear();
        state.pending_summaries.clear();
        state.app_type_cache.clear();
        state.feedback_tick_counter = 0;
    }
    !decision.proceed
}

/// Per-tick separation between foreground activity metadata events and
/// screen/OCR/accessibility content capture (ADR-037, #14100).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MonitorTickPermission {
    /// True when `Event::Window` and `Event::Context` foreground metadata
    /// collection is permitted under `CONS-PC02` and `monitor.activity_events_enabled`.
    pub(super) foreground_events_permitted: bool,
    /// True when screen pixel capture, OCR, ring-buffer thumbnails,
    /// accessibility tree extraction, and visual GUI intelligence are permitted.
    pub(super) screen_content_permitted: bool,
}

impl MonitorTickPermission {
    #[must_use]
    pub(super) fn evaluate(
        config: Option<&AppConfig>,
        consent: &maekon_core::consent::ConsentPermissions,
        paused: bool,
    ) -> Self {
        let Some(cfg) = config else {
            return Self {
                foreground_events_permitted: false,
                screen_content_permitted: false,
            };
        };
        Self {
            foreground_events_permitted: crate::scheduler::foreground_activity_permitted_now(
                cfg, consent, paused,
            ),
            screen_content_permitted: crate::scheduler::capture_permitted_now(cfg, consent, paused),
        }
    }

    #[must_use]
    pub(super) const fn with_os_capture_permission(self, os_capture_ok: bool) -> Self {
        Self {
            foreground_events_permitted: self.foreground_events_permitted,
            screen_content_permitted: self.screen_content_permitted && os_capture_ok,
        }
    }

    #[must_use]
    pub(super) const fn allows_capture_cache(self) -> bool {
        self.foreground_events_permitted && self.screen_content_permitted
    }

    #[must_use]
    pub(super) const fn allows_accessibility_extraction(
        self,
        skip_expensive: bool,
        capture_excluded: bool,
    ) -> bool {
        self.screen_content_permitted && !skip_expensive && !capture_excluded
    }

    #[must_use]
    pub(super) const fn denies_pixel_capture(
        self,
        capture_excluded: bool,
        defer_heavy: bool,
        skip_expensive: bool,
    ) -> bool {
        !self.screen_content_permitted || capture_excluded || defer_heavy || skip_expensive
    }
}

/// Capture-time exclusion decision for one monitor tick (#7909, T1.1).
///
/// The UI promises excluded/sensitive apps are excluded *from capture*, not
/// merely from egress, so the monitor loop gates every content-capture surface
/// of a tick (AX text extraction, ring thumbnail, trigger capture, post-event
/// forced capture, detection re-analysis) on this flag. Metadata context/window
/// events still flow (regime tracking depends on them) — they are PII-sanitized
/// at source and the egress boundary applies the same policy before upload.
///
/// A missing config snapshot falls back to `PrivacyConfig::default()`, whose
/// `auto_exclude_sensitive = true` keeps the sensitive-app auto-detection
/// fail-safe rather than fail-open.
pub(super) fn tick_capture_excluded(
    config: Option<&AppConfig>,
    app_name: &str,
    window_title: &str,
) -> bool {
    match config {
        Some(cfg) => {
            maekon_vision::privacy::should_exclude_by_policy(&cfg.privacy, app_name, window_title)
        }
        None => maekon_vision::privacy::should_exclude_by_policy(
            &PrivacyConfig::default(),
            app_name,
            window_title,
        ),
    }
}

/// Re-read the frontmost app immediately before a content grab and report
/// whether it changed since `snapshot_app` (the app resolved at tick start).
///
/// Closes the capture window-switch TOCTOU (#8054 P3-1): judgment + metadata
/// are taken from the tick-start snapshot, but the actual grab happens later in
/// the tick. If the user switched windows in between, the grab would pair stale
/// metadata with fresh pixels — and could capture an app that became frontmost
/// after the tick-start exclusion check. Missing or failed observations veto
/// the grab; unavailable foreground information is not evidence of stability.
pub(super) async fn frontmost_app_switched_since(
    activity_monitor: &dyn ActivityMonitor,
    snapshot_app: &str,
) -> bool {
    match activity_monitor.collect_active_context().await {
        Ok(ctx) => ctx
            .active_window
            .map(|window| window.app_name != snapshot_app)
            .unwrap_or(true),
        Err(_) => true,
    }
}

/// Whether any currently-visible window belongs to an excluded/sensitive app
/// (#8054 P2-4 partial-occlusion guard).
///
/// `visible_apps` is the owner-app names of on-screen windows (from
/// [`maekon_monitor::visible_window_app_names`]). The active app is already
/// gated by [`tick_capture_excluded`]; this catches a *background* excluded app
/// sharing the same display, which a full-monitor grab would otherwise record.
/// Title-based matching is unavailable for background windows (titles need
/// screen-recording permission), so this is app-name / sensitive-app based. A
/// missing config falls back to the fail-safe [`PrivacyConfig::default`].
pub(super) fn any_excluded_app_visible(
    config: Option<&AppConfig>,
    visible_apps: &[String],
) -> bool {
    let default_privacy;
    let privacy = match config {
        Some(cfg) => &cfg.privacy,
        None => {
            default_privacy = PrivacyConfig::default();
            &default_privacy
        }
    };
    visible_apps
        .iter()
        .any(|app| maekon_vision::privacy::should_exclude_by_policy(privacy, app, ""))
}

#[derive(Debug, Clone, Default)]
pub(super) struct ActiveWindowSnapshot {
    pub(super) app_name: String,
    pub(super) window_title: String,
    pub(super) window_bounds: Option<WindowBounds>,
    pub(super) app_bundle_id: Option<String>,
}

impl ActiveWindowSnapshot {
    pub(super) fn from_context(ctx: &UserContext) -> Self {
        let Some(window) = ctx.active_window.as_ref() else {
            return Self::default();
        };

        Self {
            app_name: window.app_name.clone(),
            window_title: window.title.clone(),
            window_bounds: window.bounds,
            app_bundle_id: window.app_bundle_id.clone(),
        }
    }
}

#[derive(Default)]
pub(super) struct RingThumbnailCadence {
    last_capture_at: Option<Instant>,
}

impl RingThumbnailCadence {
    pub(super) fn should_capture(&mut self, now: Instant, throttle: Duration) -> bool {
        let throttle = throttle.max(Duration::from_millis(100));
        let should_capture = self
            .last_capture_at
            .map(|last| now.duration_since(last) >= throttle)
            .unwrap_or(true);

        if should_capture {
            self.last_capture_at = Some(now);
        }

        should_capture
    }
}

/// Late observation shared by ring and main/post acquisition routes.
/// App names and the existing visible-owner adapter are not native scene permits.
pub(super) struct CaptureGrabGuard<'a> {
    pub(super) activity_monitor: &'a dyn ActivityMonitor,
    pub(super) snapshot_app: &'a str,
    pub(super) config: Option<&'a AppConfig>,
    pub(super) visible_apps: Option<&'a (dyn Fn() -> Vec<String> + Sync)>,
}

impl CaptureGrabGuard<'_> {
    pub(super) async fn denied(&self) -> bool {
        frontmost_app_switched_since(self.activity_monitor, self.snapshot_app).await
            || self
                .visible_apps
                .is_some_and(|read| any_excluded_app_visible(self.config, &read()))
    }
}

pub(super) struct RingThumbnailContext<'a> {
    pub(super) guard: CaptureGrabGuard<'a>,
    pub(super) expected: Option<&'a maekon_core::models::context::WindowInfo>,
    pub(super) context_enabled: bool,
    pub(super) pause: &'a CapturePauseState,
    pub(super) accepted_epoch: Option<u64>,
    pub(super) window_title: &'a str,
    pub(super) focused_element: Option<&'a FocusedElementInfo>,
    pub(super) window_bounds: Option<&'a WindowBounds>,
}

impl RingThumbnailContext<'_> {
    fn pause_denied(&self) -> bool {
        self.accepted_epoch
            .is_none_or(|epoch| self.pause.check(epoch).is_err())
    }

    /// Recheck the tick's epoch after the asynchronous app observation.
    pub(super) async fn denied(&self, ring: &CaptureRingBuffer) -> bool {
        let denied = self.pause_denied() || self.guard.denied().await || self.pause_denied();
        if denied {
            ring.clear();
        }
        denied
    }
}

pub(super) enum PreviewOutcome<T = Option<ContextOcrSample>> {
    Skipped,
    Denied,
    Captured(CapturePermit, T),
}

impl PreviewOutcome {
    /// Bind analysis to this acquisition, including any later retry between previews.
    pub(super) async fn analyze(
        self,
        ocr: &mut ContextOcr,
        enabled: bool,
        bind: impl FnOnce() -> Option<super::analysis_invocation_guard::AnalysisGrant>,
        invalidate: impl FnOnce(),
    ) -> PreviewOutcome<(Instant, Option<String>)> {
        let (origin, sample) = match self {
            Self::Captured(origin, sample) => (origin, sample),
            Self::Denied => return PreviewOutcome::Denied,
            Self::Skipped => return PreviewOutcome::Skipped,
        };
        let Some(sample) = sample.filter(|_| enabled) else {
            ocr.discard();
            if enabled {
                invalidate();
            }
            return PreviewOutcome::Captured(origin, (Instant::now(), None));
        };
        let Some(grant) = bind() else {
            return PreviewOutcome::Denied;
        };
        let sampled_at = sample.sampled_at;
        let grant = std::sync::Arc::new(grant);
        let original = grant.clone();
        let text = ocr
            .refresh(sample, &origin, invalidate, move || {
                original.check().is_ok()
            })
            .await;
        if grant.check().is_err() {
            return PreviewOutcome::Denied;
        }
        PreviewOutcome::Captured(origin, (sampled_at, text))
    }
}

pub(super) async fn capture_ring_thumbnail_if_due(
    cadence: &mut RingThumbnailCadence,
    processor: &dyn FrameProcessor,
    ring_buffer: &CaptureRingBuffer,
    context: &RingThumbnailContext<'_>,
    throttle: Duration,
) -> PreviewOutcome {
    if context.pause_denied() {
        ring_buffer.clear();
        return PreviewOutcome::Denied;
    }
    if !cadence.should_capture(Instant::now(), throttle) {
        return PreviewOutcome::Skipped;
    }
    if context.denied(ring_buffer).await {
        return PreviewOutcome::Denied;
    }
    let Ok(origin) = processor.begin_capture(context.expected) else {
        ring_buffer.clear();
        return PreviewOutcome::Denied;
    };
    let result = processor
        .preview_authorized(context.window_bounds, &origin, context.context_enabled)
        .await;
    let mut preview = match result {
        Ok(preview) => preview,
        Err(error) => {
            if context.pause_denied()
                || matches!(
                    error,
                    maekon_core::error::CoreError::PermissionDenied { .. }
                )
                || origin.check(CaptureAccess::CurrentScene).is_err()
            {
                ring_buffer.clear();
            }
            return PreviewOutcome::Denied;
        }
    };
    if context.denied(ring_buffer).await || origin.check(CaptureAccess::CurrentScene).is_err() {
        preview.thumbnail.zeroize();
        ring_buffer.clear();
        return PreviewOutcome::Denied;
    }
    let frame = RingFrame {
        timestamp: Utc::now(),
        thumbnail_data: preview.thumbnail,
        app_name: context.guard.snapshot_app.to_string(),
        window_title: context.window_title.to_string(),
        accessibility_elements: context
            .focused_element
            .map(|focused| {
                vec![AccessibilityElement {
                    role: focused.role.clone(),
                    label: focused.label.clone().unwrap_or_default(),
                    bounds: focused.position,
                }]
            })
            .unwrap_or_default(),
    };
    if ring_buffer.push_authorized(frame, origin.clone()).is_err() {
        ring_buffer.clear();
        return PreviewOutcome::Denied;
    }
    PreviewOutcome::Captured(origin, preview.sample)
}

/// Every historical image carries its own authority, even across app switches.
pub(super) async fn flush_pre_event(
    ring: &CaptureRingBuffer,
    importance: f32,
    trigger: &CapturePermit,
    storage: &dyn maekon_core::ports::frame_storage::FrameStoragePort,
) {
    let Ok(entries) = ring.flush_authorized(importance, trigger) else {
        ring.clear();
        return;
    };
    for mut entry in entries {
        if trigger.check(CaptureAccess::Retain).is_ok()
            && entry.permit.check(CaptureAccess::Retain).is_ok()
            && !entry.frame.thumbnail_data.is_empty()
            && storage
                .save_frame_authorized(
                    entry.frame.timestamp,
                    &entry.frame.thumbnail_data,
                    &entry.permit,
                )
                .await
                .is_err()
        {
            tracing::debug!("pre-event frame write refused");
        }
        entry.frame.thumbnail_data.zeroize();
    }
}

pub(super) async fn capture_post_event(
    processor: &dyn FrameProcessor,
    bounds: Option<&WindowBounds>,
    origin: &CapturePermit,
    storage: &dyn maekon_core::ports::frame_storage::FrameStoragePort,
) {
    if origin.check(CaptureAccess::CurrentScene).is_err() {
        return;
    }
    if let Ok(mut bytes) = processor.thumbnail_authorized(bounds, origin).await {
        if origin.check(CaptureAccess::CurrentScene).is_ok()
            && storage
                .save_frame_authorized(Utc::now(), &bytes, origin)
                .await
                .is_err()
        {
            tracing::debug!("post-event frame write refused");
        }
        bytes.zeroize();
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod event_only_tests {
    use super::*;
    use crate::scheduler::loops::helpers::redact_window_title;
    use maekon_core::config_manager::ConfigManager;
    use maekon_core::consent::{ConsentManager, ConsentPermissions};
    use maekon_core::models::event::{ContextEvent, Event};
    use maekon_core::models::focused_element::ElementRect;
    use maekon_core::models::frame::BoundingBox;
    use maekon_core::ports::consent_manager::{ConsentGate, ConsentManagerPort};
    use maekon_core::ports::storage::StorageService;
    use maekon_monitor::window_layout::WindowLayoutTracker;
    use maekon_storage::sqlite::SqliteStorage;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;

    fn unique_tmp_path(suffix: &str) -> std::path::PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nonce = format!(
            "{}_{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        std::env::temp_dir().join(format!("maekon_event_only_{nonce}_{suffix}"))
    }

    #[tokio::test]
    async fn deferred_preview_releases_its_reader_on_real_settings_change_or_revocation() {
        use super::super::analysis_invocation_guard::AnalysisGrant;
        use maekon_core::error::CoreError;
        use maekon_core::ports::vision::CaptureGuard;

        // Isolate the analysis grant: this synthetic display keeps allowing OCR.
        struct Display;
        impl CaptureGuard for Display {
            fn display_id(&self) -> Option<u32> {
                Some(7)
            }
            fn check(&self, _: CaptureAccess) -> Result<(), CoreError> {
                Ok(())
            }
        }

        for revoke in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let config = ConfigManager::with_paths(dir.path().join("config.json"), None).unwrap();
            let switch = |enabled| {
                config
                    .update_with(|settings| {
                        settings.analysis.enabled = enabled;
                        Ok(())
                    })
                    .unwrap();
            };
            switch(true);
            let consent: Arc<dyn ConsentManagerPort> =
                Arc::new(ConsentManager::new(dir.path().join("consent.json")));
            consent
                .grant_consent(
                    ConsentPermissions {
                        screen_capture: true,
                        ocr_processing: true,
                        activity_pattern_learning: true,
                        ..Default::default()
                    },
                    30,
                )
                .unwrap();
            let bind = || AnalysisGrant::bind(Some(config.clone()), Some(consent.clone()));
            let origin = CapturePermit::new(Arc::new(Display));
            let mut ocr = ContextOcr::new();
            let held = Arc::new(());
            for version in [1, 2] {
                let lifetime = held.clone();
                let sample = ContextOcrSample {
                    signature: vec![version],
                    sampled_at: Instant::now(),
                    reader: Box::pin(async move {
                        drop(lifetime);
                        assert_eq!(version, 1, "superseded reader must not run");
                        Ok(Some("initial".into()))
                    }),
                };
                let mut stale = false;
                let result = PreviewOutcome::Captured(origin.clone(), Some(sample))
                    .analyze(&mut ocr, true, bind, || stale = true)
                    .await;
                let PreviewOutcome::Captured(_, (_, hint)) = result else {
                    panic!("eligible acquisition denied");
                };
                assert!(stale);
                assert_eq!(hint.as_deref(), (version == 1).then_some("initial"));
            }
            assert_eq!(Arc::strong_count(&held), 2);
            if revoke {
                consent.revoke_consent().unwrap();
            } else {
                switch(false);
                switch(true);
                assert!(bind().is_some(), "a new grant is possible again");
            }
            assert!(ocr.resume().await.is_none());
            assert_eq!(
                Arc::strong_count(&held),
                1,
                "release before the next attempt"
            );
        }
    }

    #[test]
    fn monitor_tick_permission_covers_every_boolean_axis() {
        let granted_all = ConsentPermissions {
            screen_capture: true,
            app_usage_analytics: true,
            ..Default::default()
        };
        assert_eq!(
            MonitorTickPermission::evaluate(None, &granted_all, false),
            MonitorTickPermission {
                foreground_events_permitted: false,
                screen_content_permitted: false,
            }
        );

        let full_cfg = AppConfig::default_config();
        let full = MonitorTickPermission::evaluate(Some(&full_cfg), &granted_all, false);
        assert_eq!(
            full,
            MonitorTickPermission {
                foreground_events_permitted: true,
                screen_content_permitted: true,
            }
        );
        assert!(full.allows_capture_cache());
        assert_eq!(
            full.with_os_capture_permission(false),
            MonitorTickPermission {
                foreground_events_permitted: true,
                screen_content_permitted: false,
            }
        );
        assert!(!full
            .with_os_capture_permission(false)
            .allows_capture_cache());

        let event_only = MonitorTickPermission {
            foreground_events_permitted: true,
            screen_content_permitted: false,
        };
        assert!(!event_only.allows_capture_cache());
        assert_eq!(event_only.with_os_capture_permission(true), event_only);

        let closed_all = MonitorTickPermission {
            foreground_events_permitted: false,
            screen_content_permitted: true,
        };
        assert!(!closed_all.allows_capture_cache());

        // allows_accessibility_extraction: all 4 single-axis flips.
        assert!(full.allows_accessibility_extraction(false, false));
        assert!(!event_only.allows_accessibility_extraction(false, false));
        assert!(!full.allows_accessibility_extraction(true, false));
        assert!(!full.allows_accessibility_extraction(false, true));

        // denies_pixel_capture: all 5 single-axis flips.
        assert!(!full.denies_pixel_capture(false, false, false));
        assert!(event_only.denies_pixel_capture(false, false, false));
        assert!(full.denies_pixel_capture(true, false, false));
        assert!(full.denies_pixel_capture(false, true, false));
        assert!(full.denies_pixel_capture(false, false, true));
    }

    #[tokio::test]
    async fn locked_capture_disabled_persists_window_and_context_events_with_zero_pixels() {
        let cfg_path = unique_tmp_path("config.json");
        let managed_path = unique_tmp_path("managed.json");
        std::fs::write(
            &managed_path,
            r#"{
                "schema_version": 2,
                "vision": { "capture_enabled": false },
                "privacy": { "min_pii_filter_level": "Standard" },
                "features": { "activity_events": "allowed_with_user_consent" }
            }"#,
        )
        .expect("write managed.json");

        let cm = ConfigManager::with_paths(cfg_path, Some(managed_path))
            .expect("load ConfigManager with managed.json");
        assert!(!cm.snapshot().vision.capture_enabled);
        let mut override_attempt = cm.get();
        override_attempt.vision.capture_enabled = true;
        assert_eq!(
            cm.detect_managed_violations(&override_attempt),
            vec!["vision.capture_enabled"]
        );

        let consent_mgr = Arc::new(ConsentManager::new(unique_tmp_path("consent.json")));
        let consent_port: Option<Arc<dyn ConsentManagerPort>> =
            Some(consent_mgr.clone() as Arc<dyn ConsentManagerPort>);

        let storage = SqliteStorage::open_in_memory(30).expect("in-memory sqlite");
        let pause = CapturePauseState::new(Arc::new(AtomicBool::new(false)));
        let ring = CaptureRingBuffer::new(3, 2, 0.5);
        let mut cache_epoch = CaptureCacheEpoch::default();
        let window_tracker = WindowLayoutTracker::new();
        let mut prev_app: Option<String> = None;

        // Pre-populate transient RAM buffers to prove event-only ticks zeroize them.
        let mut last_frame_rgba = Some((vec![0xAA; 16], 2, 2));
        let mut last_ocr_regions = vec![OcrRegion {
            text: "sensitive-pixel-text".to_string(),
            bbox: BoundingBox {
                x: 0,
                y: 0,
                width: 10,
                height: 10,
            },
            confidence: 0.99,
        }];
        let mut last_focused_element = Some(FocusedElementInfo {
            role: "AXTextField".to_string(),
            label: Some("secret-label".to_string()),
            value_length: Some(12),
            extracted_text: Some("secret-value".to_string()),
            position: Some(ElementRect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 24.0,
            }),
        });
        let mut last_gui_summary = None;

        // 1. CONS-PC02: managed policy cannot collect anything before user consent.
        let unconsented_snap = ConsentGate::from_ref(consent_port.as_ref()).permissions_snapshot();
        let unconsented_perm =
            MonitorTickPermission::evaluate(Some(&cm.snapshot()), &unconsented_snap, false);
        assert!(!unconsented_perm.foreground_events_permitted);
        assert!(!unconsented_perm.screen_content_permitted);

        // 2. Employee grants foreground app + window-title consent (screen_capture remains false).
        consent_mgr
            .grant_consent(
                ConsentPermissions {
                    screen_capture: false,
                    app_usage_analytics: true,
                    window_title_collection: true,
                    ..Default::default()
                },
                30,
            )
            .expect("grant event-only consent");

        let consent = ConsentGate::from_ref(consent_port.as_ref()).permissions_snapshot();
        let cfg_snap = cm.snapshot();

        // Revert-red differential proof (#14100 AC2): the pre-ADR-037 gate
        // (`capture_permitted_now`) closes here (`false`), which would skip the tick
        // and leave `persisted.len() == 0` (turning the assertions below RED).
        assert!(
            !crate::scheduler::capture_permitted_now(&cfg_snap, &consent, false),
            "pre-ADR-037 screen capture gate must remain closed when vision.capture_enabled=false"
        );

        let mut pixel_grab_attempts = 0usize;
        let mut ax_extract_attempts = 0usize;

        for (app_name, raw_title) in [
            ("ErpClient", "Purchase Order PO-2026-104"),
            ("Browser", "Quote for buyer@corp.example.com"),
        ] {
            let tick_perm = MonitorTickPermission::evaluate(Some(&cfg_snap), &consent, false)
                .with_os_capture_permission(false);
            let cache_decision = cache_epoch.observe(tick_perm.allows_capture_cache(), &pause);
            let _ = discard_closed_capture_cache(
                cache_decision,
                &ring,
                &mut last_frame_rgba,
                &mut last_ocr_regions,
                &mut last_focused_element,
                &mut last_gui_summary,
                None,
            );
            assert!(
                tick_perm.foreground_events_permitted,
                "foreground events must stay permitted when vision.capture_enabled=false is locked"
            );
            assert!(!tick_perm.screen_content_permitted);

            if tick_perm.allows_accessibility_extraction(false, false) {
                ax_extract_attempts += 1;
            }
            if !tick_perm.denies_pixel_capture(false, false, false) {
                pixel_grab_attempts += 1;
            }

            let redacted =
                redact_window_title(raw_title.to_string(), consent.window_title_collection);
            let masked_title = maekon_vision::privacy::sanitize_title_with_level(
                &redacted,
                cfg_snap.privacy.pii_filter_level,
            );

            if let Some(layout_event) = window_tracker.update(
                app_name,
                &masked_title,
                Some(WindowBounds {
                    x: 0,
                    y: 0,
                    width: 1280,
                    height: 800,
                }),
            ) {
                storage
                    .save_event(&Event::Window(layout_event))
                    .await
                    .expect("save Window event");
            }
            let ctx_event = Event::Context(ContextEvent {
                app_name: app_name.to_string(),
                window_title: masked_title,
                prev_app_name: prev_app.clone(),
                timestamp: Utc::now(),
                input_activity_level: 0.5,
            });
            storage
                .save_event(&ctx_event)
                .await
                .expect("save Context event");
            prev_app = Some(app_name.to_string());
        }

        // Zero pixels, zero OCR regions, zero AX tree reads, zero ring-buffer frames.
        assert_eq!(pixel_grab_attempts, 0);
        assert_eq!(ax_extract_attempts, 0);
        assert_eq!(ring.len(), 0);
        assert!(last_frame_rgba.is_none());
        assert!(last_ocr_regions.is_empty());
        assert!(last_focused_element.is_none());

        // App/window switch events ARE persisted with PII masked at Standard floor.
        let persisted = storage
            .get_events(
                Utc::now() - chrono::Duration::minutes(5),
                Utc::now() + chrono::Duration::minutes(5),
                100,
            )
            .await
            .expect("query persisted events");
        let window_events: Vec<_> = persisted
            .iter()
            .filter_map(|e| match e {
                Event::Window(w) => Some(w),
                _ => None,
            })
            .collect();
        let context_events: Vec<_> = persisted
            .iter()
            .filter_map(|e| match e {
                Event::Context(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(window_events.len(), 2);
        assert_eq!(context_events.len(), 2);
        let erp_ctx = context_events
            .iter()
            .find(|c| c.app_name == "ErpClient")
            .expect("ErpClient context event must be persisted");
        assert_eq!(erp_ctx.prev_app_name, None);
        let browser_ctx = context_events
            .iter()
            .find(|c| c.app_name == "Browser")
            .expect("Browser context event must be persisted");
        assert_eq!(browser_ctx.prev_app_name.as_deref(), Some("ErpClient"));
        assert!(
            !browser_ctx.window_title.contains("buyer@corp.example.com"),
            "persisted window title must mask email PII: {}",
            browser_ctx.window_title
        );
    }
}
