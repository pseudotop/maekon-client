use chrono::Utc;
use maekon_core::capture_gate;
use maekon_core::models::event::{Event, InputActivityEvent, KeyboardActivity, MouseActivity};
use maekon_core::models::frame::OcrRegion;
use maekon_core::ports::consent_manager::ConsentGate;
use maekon_core::ports::vision::{CaptureAccess, CapturePermit};
use maekon_monitor::idle::IdleTracker;
use maekon_monitor::input_activity::InputActivityCollector;
use maekon_monitor::window_layout::WindowLayoutTracker;
use maekon_vision::ring_buffer::CaptureRingBuffer;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::Manager;
use tracing::{debug, info, warn};

use super::super::egress_policy::PlatformEgressPolicy;
use super::super::gui_pipeline::gui_feedback_pii_level;
use super::super::shared_regime_state::SharedRegimeState;
use super::super::Scheduler;
use super::coaching_helper::{CoachingEvalContext, CoachingTickState};
use super::helpers::{
    audit_consent_and_pii_changes, build_segment_stats_snapshot, emit_heatmap_and_goals,
    emit_pointer_context_highlight, handle_event_analysis_with_capture_origin,
    handle_frame_capture, handle_idle_tick, redact_window_title, EventAnalysisWorker,
    FrameCapturePolicy, IdleTickServices, PointerContextEmitterState,
};
use super::monitor_phases::{
    capture_ring_thumbnail_if_due, ActiveWindowSnapshot, CaptureGrabGuard, ContextOcr,
    MonitorChangeSource, MonitorTickPermission, PreviewOutcome, RingThumbnailCadence,
    RingThumbnailContext,
};
use crate::focus_mode::FocusModeState;

impl Scheduler {
    #[tracing::instrument(skip_all)]
    #[allow(clippy::too_many_arguments)]
    pub(in crate::scheduler) fn spawn_monitor_loop(
        &self,
        poll: Duration,
        idle_threshold: u64,
        session_id: String,
        egress_policy: Arc<PlatformEgressPolicy>,
        input_collector: Arc<InputActivityCollector>,
        adaptive_trigger_state: Option<super::super::AdaptiveTriggerState>,
        shared_regime: Arc<SharedRegimeState>,
        focus_mode: Arc<FocusModeState>,
        mut shutdown_rx: tokio::sync::watch::Receiver<bool>,
        app_handle: Option<tauri::AppHandle>,
    ) -> tokio::task::JoinHandle<()> {
        let act_mon = self.activity_monitor.clone();
        let trigger = self.capture_trigger.clone();
        let processor = self.frame_processor.clone();
        let storage1 = self.storage.clone();
        let sqlite1 = self.sqlite_storage.clone();
        let frame_storage1 = self.frame_storage.clone();
        let uploader1 = self.batch_sink.clone();
        let egress1 = egress_policy;
        let session1 = session_id;
        let notif1 = self.notification_manager.clone();
        let focus1 = self.focus_analyzer.clone();
        // #7652: shared runtime slot (Arc<RwLock<Option<Arc<ContextAnalyzer>>>>).
        // This loop only READS it (single-writer: `spawn_analysis_loop` owns
        // install/teardown) — re-read once per tick below so a runtime
        // enable/disable transition is observed without a restart.
        let context_analyzer1 = self.context_analyzer.clone();
        // E20-24 (#4816): live suggestion queue for the event-driven analysis producer.
        #[cfg(feature = "local-suggestions")]
        let event_suggestion_queue1 = self.suggestion_manager.as_ref().map(|m| m.queue().clone());
        #[cfg(feature = "local-suggestions")]
        let event_suggestion_manager1 = self.suggestion_manager.clone();
        #[cfg(not(feature = "local-suggestions"))]
        let event_suggestion_queue1: Option<
            std::sync::Arc<tokio::sync::Mutex<maekon_suggestion::queue::SuggestionQueue>>,
        > = None;
        // #7914: shared FeedbackScorer handle for the uniform relevance gate on
        // every LOCAL producer this loop feeds. `None` => pass-through (cfg fork
        // lives on the accessor to keep this LOC-capped loop cfg-free).
        let scorer_for_gates = self.relevance_scorer();
        let input_collector1 = input_collector;
        let accessibility_extractor1 = self.accessibility_extractor.clone();
        let config_manager1 = self.config_manager.clone();
        let consent_manager1 = self.consent_manager.clone();
        let coaching_engine_ref = self.coaching_engine.clone();
        let overlay_ref = self.magic_overlay.clone();
        let coaching_storage_ref = self.coaching_storage.clone();
        let coaching_analysis_provider = self.analysis_provider.clone();
        let gui_feedback_pii_san = super::super::gui_pipeline::gui_feedback_pii_sanitizer();
        let coaching_pii_sanitizer = super::coaching_helper::build_pii_sanitizer();
        let capture_paused = self.capture_paused.clone();
        let capture_pause_state = self.capture_pause_state.clone();
        let overlay_driver_ref = self.overlay_driver.clone();
        let detection_active = self.detection_active.clone();
        let scene_finder_slot = self.scene_finder_slot.clone();
        let event_tx_mon = self.event_tx.clone();
        let screen_change_runtime = self.resolve_screen_change_runtime();

        tokio::spawn(async move {
            let mut prev_app: Option<String> = None;
            let mut prev_window_title: Option<String> = None;
            // #7909: previous tick's capture-exclusion state — the ledger records
            // one "capture_blocked" entry per transition INTO an excluded app,
            // not one per 1s tick.
            let mut prev_capture_excluded = false;
            let mut prev_idle_secs: u64 = 0;
            let mut interval = super::intervals::coalescing_interval(poll);
            let mut focus_block = super::autostart_helper::FocusBlockState::default();
            let mut idle_tracker = IdleTracker::new(Some(idle_threshold));
            let mut adaptive_trigger_state = adaptive_trigger_state;
            let window_tracker = WindowLayoutTracker::new();
            let input_collector = input_collector1;
            let ring_buffer = CaptureRingBuffer::new(6, 2, 0.5); // dashcam: 6 slots, 2 post-event, 0.5 threshold
            let mut event_worker = EventAnalysisWorker::new();
            let mut context_ocr = ContextOcr::new();
            let mut pixel_origin: Option<CapturePermit> = None;
            let mut thumbnail_cadence = RingThumbnailCadence::default();
            let mut capture_cache_epoch = super::monitor_phases::CaptureCacheEpoch::default();
            let mut change_source = MonitorChangeSource::new(screen_change_runtime);

            // GUI Activity Intelligence state (carried across ticks)
            use maekon_core::models::focused_element::FocusedElementInfo;
            use maekon_core::models::gui_activity::GuiActivitySummary;
            let mut last_gui_summary: Option<GuiActivitySummary> = None;
            let mut last_focused_element: Option<FocusedElementInfo> = None;
            let mut last_ocr_regions: Vec<OcrRegion> = Vec::new();
            let mut last_frame_rgba: Option<(Vec<u8>, u32, u32)> = None;
            let mut focus_hl = super::detection_helper::FocusHighlightState::new();
            let mut coaching_tick_state = CoachingTickState::new();
            let mut pointer_context_state = PointerContextEmitterState::default();
            let mut last_retention_check = Instant::now();
            let mut prev_full_text_consent = false;
            let mut prev_pii_level = config_manager1
                .as_ref()
                .map(|cm| cm.get().analysis.text_intelligence.pii_extraction_level)
                .unwrap_or_default();
            let mut ts_notify_state = (false, None::<Instant>); // A.18: (prev_active, last_notified)
                                                                // #4795/#4798: power-aware cadence counter (increments by 1 each 1s tick).
                                                                // Used to decide the idle-backoff + battery-saver throttle phase — idle/TS notification
                                                                // ticks are unaffected; only the expensive collect_context/AX/analysis blocks are gated.
            let mut power_tick_counter: u64 = 0;
            // #8686 AC4: OS screen-capture permission edge watch (mid-session
            // TCC revocation → fail-closed stop + one-shot recovery surface).
            let mut os_permission_watch = capture_gate::OsPermissionWatch::default();

            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        // E20-4 (#4796): take ONE cheap Arc<AppConfig> snapshot per tick
                        // and read all sub-trees off it, instead of calling
                        // `config_manager1.get()` (a FULL deep clone of AppConfig)
                        // multiple times per 1s tick. The snapshot is the same value
                        // every per-call `get()` would have observed at tick start
                        // (both read `sender.borrow()`), so semantics + the ≤1s
                        // propagation window are unchanged — only the per-second
                        // deep-clone heap churn on the idle hot path is removed.
                        let config_snapshot = config_manager1.as_ref().map(|cm| cm.snapshot());
                        // One live fail-closed consent snapshot per tick. Idle,
                        // switch, capture, and analysis paths consume the same
                        // point-in-time value so own-field gates cannot disagree.
                        let consent = ConsentGate::from_ref(consent_manager1.as_ref())
                            .permissions_snapshot();
                        if let Some(ref focus) = focus1 {
                            // Reconcile before any composite capture-gate `continue`.
                            // Expired/update-required/missing consent must clear
                            // pattern state even when capture work is skipped.
                            focus
                                .reconcile_activity_pattern_consent(&consent)
                                .await;
                        }
                        // #7652: re-read the shared analyzer slot once per tick — the
                        // guard is cloned and dropped immediately (no `.await` held),
                        // so a runtime install/teardown by `spawn_analysis_loop`
                        // (analysis.enabled flip) is picked up without a restart.
                        let context_analyzer_now = context_analyzer1.read().clone();
                        // A4: Focus mode auto-expiry check
                        if focus_mode.check_expiry() {
                            if let Some(ref overlay) = overlay_ref {
                                overlay.emit_focus_mode(false, false);
                            }
                            info!("Focus mode expired — auto-deactivated");
                        }
                        let idle_outcome = handle_idle_tick(
                            &mut idle_tracker,
                            IdleTickServices {
                                sqlite: &sqlite1,
                                notif: &notif1,
                                focus: &focus1,
                                consent: consent.clone(),
                                input_collector: &input_collector,
                                event_tx: &event_tx_mon,
                            },
                            prev_idle_secs,
                            focus_mode.is_active(),
                        ).await;
                        let new_idle_secs = idle_outcome.idle_secs;
                        let idle_resume_suggestions = idle_outcome.resume_suggestions;
                        // #7492: FocusAnalyzer idle-resume can produce rule
                        // suggestions (notably playbook-pattern flushes). It
                        // now runs on the real Idle→Active edge, so mirror the
                        // app-switch/focus-loop bridge: server coexistence,
                        // regime filter, then live queue + overlay refresh.
                        #[cfg(feature = "local-suggestions")]
                        if !idle_resume_suggestions.is_empty() {
                            let idle_resume_queue_for_push = {
                                let server_recent = match config_snapshot
                                    .as_ref()
                                    .map(|cfg| cfg.analysis.server_coexistence_lookback_secs)
                                {
                                    Some(lookback) => {
                                        let sqlite_coexist = sqlite1.clone();
                                        tokio::task::spawn_blocking(move || {
                                            sqlite_coexist
                                                .has_recent_server_suggestions(lookback)
                                        })
                                        .await
                                        .unwrap_or_else(|join_err| {
                                            warn!(
                                                "idle-resume coexistence check task panicked: {join_err}"
                                            );
                                            Ok(false)
                                        })
                                        .unwrap_or(false)
                                    }
                                    None => false,
                                };
                                if server_recent {
                                    None
                                } else {
                                    event_suggestion_queue1.as_ref()
                                }
                            };
                            if let Some(q) = idle_resume_queue_for_push {
                                // #7914: uniform gate seam — regime filter + learned
                                // per-regime acceptance + FeedbackScorer, applied inside
                                // enqueue_and_surface like every other LOCAL producer.
                                let idle_resume_regime = shared_regime.snapshot().regime;
                                let idle_resume_gates = super::helpers::relevance_gates(
                                    scorer_for_gates.as_ref(),
                                    idle_resume_regime.as_ref(),
                                    adaptive_trigger_state.as_ref(),
                                );
                                let idle_resume_on_changed = overlay_ref.as_ref().map(|o| {
                                    let o = o.clone();
                                    move |c: usize| o.emit_suggestions_changed(c)
                                });
                                let idle_resume_on_changed_ref: Option<
                                    &(dyn Fn(usize) + Send + Sync),
                                > = idle_resume_on_changed
                                    .as_ref()
                                    .map(|f| f as &(dyn Fn(usize) + Send + Sync));
                                super::helpers::enqueue_and_surface(
                                    q,
                                    idle_resume_suggestions,
                                    idle_resume_gates,
                                    idle_resume_on_changed_ref,
                                    None,
                                    false,
                                )
                                .await;
                            }
                        }
                        #[cfg(not(feature = "local-suggestions"))]
                        let _ = idle_resume_suggestions;

                        // A.18: TS window enter/exit → desktop notify (60s debounce)
                        // #7735 E-3: `tick_ts_notifications` now takes `Option<&dyn
                        // capture_gate::TsNotifier>` (core cannot see the concrete
                        // `NotificationManager` type) — `Option` does not auto-coerce
                        // an inner reference to a trait object, so the cast is explicit.
                        capture_gate::tick_ts_notifications(
                            config_snapshot.as_deref(),
                            notif1
                                .as_deref()
                                .map(|n| n as &dyn capture_gate::TsNotifier),
                            &mut ts_notify_state.0,
                            &mut ts_notify_state.1,
                        )
                        .await;

                        // #6830: release the carried full-res RGBA frame (~33MB at 4K) + its
                        // paired OCR regions once idle backoff engages. MUST run BEFORE the
                        // consent gate and the power-backoff gate — during idle backoff most
                        // ticks `continue` at the power-backoff gate, so a drop placed after
                        // either gate would never fire in the idle window this targets. Frame
                        // and regions are dropped together to preserve the frame<->regions
                        // lockstep invariant (mirrors the empty-region reset below).
                        if capture_gate::should_release_idle_frame(new_idle_secs)
                            && (last_frame_rgba.is_some() || !last_ocr_regions.is_empty())
                        {
                            super::monitor_phases::clear_capture_pixels(&mut last_frame_rgba, &mut last_ocr_regions);
                        }

                        // PR-B1 §5.5: productive-session detection (Idle↔Active transitions, idempotent counter)
                        focus_block.tick(&mut prev_idle_secs, new_idle_secs, idle_threshold, app_handle.as_ref(), config_manager1.as_ref());
                        let paused = capture_paused.load(std::sync::atomic::Ordering::Relaxed);
                        let initial_perm = MonitorTickPermission::evaluate(
                            config_snapshot.as_deref(),
                            &consent,
                            paused,
                        );
                        // #8686 AC4: probe OS screen-recording permission only when screen
                        // content capture is permitted so event-only fleets emit no banner noise.
                        let os_capture_ok = if initial_perm.screen_content_permitted {
                            super::os_permission_helper::observe_os_capture_permission(
                                &mut os_permission_watch,
                                app_handle.as_ref(),
                                notif1
                                    .as_deref()
                                    .map(|n| n as &dyn capture_gate::TsNotifier),
                            )
                            .await
                        } else {
                            true
                        };
                        let tick_perm = initial_perm.with_os_capture_permission(os_capture_ok);
                        let capture_cache_decision = capture_cache_epoch.observe(
                            tick_perm.allows_capture_cache(),
                            &capture_pause_state,
                        );
                        if !capture_cache_decision.preserve {
                            context_ocr.discard();
                            event_worker.invalidate();
                            pixel_origin = None;
                            change_source.reset();
                        }
                        // #8045 B3 + ADR-037 (#14100): zeroize buffered RAM thumbnails/pixels/AX
                        // whenever screen content capture is closed; only skip the tick when
                        // foreground activity metadata collection is also closed.
                        let _ = super::monitor_phases::discard_closed_capture_cache(
                            capture_cache_decision,
                            &ring_buffer, &mut last_frame_rgba, &mut last_ocr_regions,
                            &mut last_focused_element, &mut last_gui_summary,
                            adaptive_trigger_state.as_mut().and_then(|state| state.gui_pipeline_state.as_mut()),
                        );
                        if !tick_perm.foreground_events_permitted {
                            debug!("monitor loop: foreground activity gate closed - skipping tick");
                            continue;
                        }

                        // ── #4795 idle adaptive backoff + #4798 battery-saver throttle ──
                        // When idle (no input ≥ MONITOR_IDLE_BACKOFF_SECS) or in battery-saver mode,
                        // stretch the cadence of the expensive osascript (collect_context) + AX + analysis.
                        // The idle/TS notification + focus_block ticks already ran every tick above, so
                        // edge detection is not delayed. On an input edge (return to active), idle_secs
                        // drops below the threshold and the 1s cadence is restored immediately.
                        let battery_saver = crate::scheduler::schedule::BATTERY_SAVER_ACTIVE
                            .load(std::sync::atomic::Ordering::Relaxed);
                        let tick_decision = crate::scheduler::schedule::decide_monitor_tick_now(
                            power_tick_counter,
                            new_idle_secs,
                        );
                        power_tick_counter = power_tick_counter.wrapping_add(1);
                        if !tick_decision.process {
                            if battery_saver || new_idle_secs >= idle_threshold {
                                event_worker.invalidate();
                                context_ocr.discard();
                            }
                            debug!(
                                idle_secs = new_idle_secs,
                                battery_saver,
                                "monitor loop: power backoff - skipping expensive context tick"
                            );
                            continue;
                        }
                        // In battery-saver mode, skip the most expensive optional blocks (AX extraction / GUI-LLM feedback).
                        let skip_expensive = tick_decision.skip_expensive;
                        let _ = change_source.observe_tick(capture_cache_decision).await;

                        // #6441 (F13): the monitor loop only uses the active window (+
                        // mouse), never ctx.processes — use the lightweight collector that
                        // skips the per-tick full process-table walk.
                        match act_mon.collect_active_context().await {
                            Ok(ctx) => {
                                let active_window = ActiveWindowSnapshot::from_context(&ctx);
                                let app_name = active_window.app_name;
                                // Own-field gate: collecting the window title requires window_title_collection consent.
                                // Even if only the composite gate (screen_capture) is granted, window_title_collection
                                // defaults to false, so the title is redacted to an empty string. CRITICAL: this is
                                // ConsentPermissions.window_title_collection (the Valid-only value from
                                // effective_permissions()), NOT a config toggle. Unifying on an empty string ensures
                                // every downstream consumer (ContextEvent / window_tracker / capture_req / focus /
                                // analysis) sees the redacted value.
                                // review4 monitor re-verify: PII-mask the (consented)
                                // title before any downstream use. redact_window_title
                                // is consent-only (raw title when granted, else empty)
                                // with NO PII masking, and the raw title was persisted
                                // at rest via save_event(Event::Window) + save_event(
                                // Event::Context) and embedded into the Context
                                // event_id PK — while every other at-rest title sink
                                // (frame metadata, analysis pipeline, egress) masks via
                                // sanitize_title_with_level. This was the lone unmasked
                                // sink (sibling of the #6298 file-path fix). Masking at
                                // the source covers window_tracker + context + the PK
                                // uniformly and matches analysis_pipeline, which masks
                                // the title before its own downstream use.
                                let (window_title, title_evidence) = {
                                    let redacted = redact_window_title(
                                        active_window.window_title,
                                        consent.window_title_collection,
                                    );
                                    let privacy = config_snapshot.as_ref().map(|cfg| &cfg.privacy);
                                    let title_pii_level = privacy
                                        .map(|privacy| privacy.pii_filter_level)
                                        .unwrap_or_default();
                                    let masked = maekon_vision::privacy::sanitize_title_with_level(
                                        &redacted,
                                        title_pii_level,
                                    );
                                    // Retain only non-content evidence from BEFORE masking,
                                    // using the same capture snapshot as the masking level.
                                    let evidence = egress1.capture_title_evidence(
                                        privacy,
                                        consent.window_title_collection.then_some(redacted.as_str()),
                                        &masked,
                                    );
                                    (masked, evidence)
                                };
                                let focus_window_title = window_title.clone();
                                let window_bounds = active_window.window_bounds;
                                let app_bundle_id = active_window.app_bundle_id;
                                let mut focus_ocr_hint: Option<String> = None;

                                // ── Capture-time exclusion (#7909, T1.1) ──
                                // Gate every content-capture surface of this tick
                                // (AX extraction, ring thumbnail, trigger capture,
                                // post-event forced capture, detection re-analysis)
                                // on the exclusion policy. Metadata events still
                                // flow; see tick_capture_excluded docs.
                                let app_changed = prev_app.as_ref() != Some(&app_name);
                                let title_changed = prev_window_title.as_ref() != Some(&focus_window_title);
                                let capture_excluded = ctx.active_window.is_none() || super::monitor_phases::tick_capture_excluded(
                                    config_snapshot.as_deref(),
                                    &app_name,
                                    &window_title,
                                );
                                if capture_excluded && !prev_capture_excluded {
                                    debug!(app = %app_name, "capture excluded by privacy policy (transition) — recording ledger entry");
                                    let consent_state = egress1.consent_state_snapshot();
                                    super::super::egress_policy::record_capture_block(
                                        &sqlite1,
                                        &consent_state,
                                    )
                                    .await;
                                }
                                prev_capture_excluded = capture_excluded;

                                input_collector.set_current_app(&app_name);
                                if let Some(ref cfg) = config_snapshot { super::focus_auto_helper::evaluate_focus_auto(&cfg.focus_auto, &focus_mode, &app_name, overlay_ref.as_ref()); }

                                // ── Accessibility API extraction (Phase 2) ──
                                // Extract focused element info per tick when enabled.
                                // Result is stored for the GUI pipeline to consume.
                                // #4798: in battery-saver mode, skip AX extraction (the most expensive optional block)
                                // and clear the highlight (same handling as the collect_context failure branch).
                                // #7909: same skip when the active app is capture-excluded — the focused
                                // element's extracted text IS captured content of the excluded app.
                                if !tick_perm.allows_accessibility_extraction(skip_expensive, capture_excluded) {
                                    super::detection_helper::clear_focus_highlight(
                                        &mut focus_hl, &overlay_driver_ref,
                                    ).await;
                                    last_focused_element = None;
                                } else if let Some(ref ax) = accessibility_extractor1 {
                                    let text_config = config_snapshot
                                        .as_ref()
                                        .map(|cfg| cfg.analysis.text_intelligence.clone())
                                        .unwrap_or_default();
                                    let full_text_consent =
                                        ConsentGate::from_ref(consent_manager1.as_ref())
                                            .may_extract_full_text();

                                    // Audit: log consent / PII level changes
                                    (prev_full_text_consent, prev_pii_level) =
                                        audit_consent_and_pii_changes(
                                            full_text_consent,
                                            prev_full_text_consent,
                                            text_config.pii_extraction_level,
                                            prev_pii_level,
                                        );

                                    match ax
                                        .extract_focused_element(
                                            text_config.pii_extraction_level,
                                            full_text_consent,
                                        )
                                        .await
                                    {
                                        Ok(info) => {
                                            last_focused_element = super::detection_helper::update_focus_highlight(
                                                info, &mut focus_hl, &overlay_driver_ref,
                                            ).await;
                                        }
                                        Err(e) => {
                                            debug!("accessibility extraction failed: {e}");
                                            super::detection_helper::clear_focus_highlight(
                                                &mut focus_hl, &overlay_driver_ref,
                                            ).await;
                                            last_focused_element = None;
                                        }
                                    }
                                }

                                if let Some(layout_event) = window_tracker.update(&app_name, &window_title, window_bounds) {
                                    // Update GUI detector + heatmap resolution from the latest layout event
                                    let (res_w, res_h) = layout_event.screen_resolution;
                                    if let Some(ref mut ts) = adaptive_trigger_state {
                                        if let Some(ref mut gui_state) = ts.gui_pipeline_state {
                                            gui_state.detector.update_resolution(res_w, res_h);
                                        }
                                        ts.heatmap_aggregator.update_resolution(res_w, res_h);
                                    }

                                    let win_event = Event::Window(layout_event);
                                    let upload_storage_id = maekon_storage::sqlite::storage_event_id(&win_event);
                                    let upload_provenance = egress1.bind_source_title(
                                        &upload_storage_id, &win_event, title_evidence.as_ref(),
                                    );
                                    match storage1.save_event_with_upload_provenance(&win_event, upload_provenance.as_ref()).await {
                                        Ok(true) => {
                                            if let Some(ref sink) = uploader1 {
                                                // #4803, #7946, #13404: evaluate live policy, enqueue Allow
                                                // with original persisted id, retire Block once, keep Defer pending.
                                                super::network::recovery::publish_persisted_upload(
                                                    &storage1,
                                                    &sqlite1,
                                                    sink,
                                                    &egress1,
                                                    upload_storage_id,
                                                    win_event,
                                                    upload_provenance.as_ref(),
                                                )
                                                .await;
                                            }
                                        }
                                        Ok(false) => {}
                                        Err(e) => warn!(err.code = %e.code(), "window event save failure: {e}"),
                                    }
                                }

                                let event = maekon_core::models::event::ContextEvent {
                                    app_name: app_name.clone(),
                                    window_title,
                                    prev_app_name: prev_app.clone(),
                                    timestamp: Utc::now(),
                                    input_activity_level: input_collector.peek_activity_level(),
                                };

                                let thumbnail_throttle = config_snapshot
                                    .as_ref()
                                    .map(|cfg| Duration::from_millis(cfg.vision.capture_throttle_ms))
                                    .unwrap_or(Duration::from_secs(5));

                                let analysis_enabled = tick_perm.screen_content_permitted && !capture_excluded && !skip_expensive
                                    && (idle_threshold == 0 || new_idle_secs < idle_threshold) && consent.ocr_processing
                                    && consent.activity_pattern_learning && context_analyzer_now.is_some()
                                    && config_snapshot.as_ref().is_some_and(|cfg| cfg.analysis.enabled);
                                let context_enabled = analysis_enabled && config_snapshot.as_ref().is_some_and(|cfg| cfg.vision.ocr_enabled);
                                let window_changed = app_changed || title_changed;
                                if window_changed || !analysis_enabled { event_worker.invalidate(); }
                                if window_changed || !context_enabled { context_ocr.discard(); }
                                if capture_excluded { ring_buffer.clear(); } else { ring_buffer.purge_denied(); }
                                if capture_excluded || pixel_origin.as_ref().is_some_and(|p|
                                    p.check(CaptureAccess::CurrentScene).is_err() || p.check(CaptureAccess::Ocr).is_err()
                                ) {
                                    super::monitor_phases::clear_capture_pixels(&mut last_frame_rgba, &mut last_ocr_regions);
                                    pixel_origin = None;
                                    last_gui_summary = None;
                                }
                                let ring_context = RingThumbnailContext {
                                    expected: ctx.active_window.as_ref(),
                                    context_enabled,
                                    pause: &capture_pause_state, accepted_epoch: capture_cache_decision.pause_epoch,
                                    guard: CaptureGrabGuard {
                                        activity_monitor: act_mon.as_ref(), snapshot_app: &app_name,
                                        config: config_snapshot.as_deref(),
                                        // The native permit checks only windows on the selected display.
                                        visible_apps: None,
                                    },
                                    window_title: &event.window_title,
                                    focused_element: last_focused_element.as_ref(),
                                    window_bounds: window_bounds.as_ref(),
                                };
                                let bp = crate::scheduler::host_backpressure::global_host_backpressure();
                                let defer_heavy = !bp.allows_heavy_work();
                                let mut tick_permit = None;
                                let mut retry_ocr = false;
                                let mut sampled_at = Instant::now();
                                let mut denied = tick_perm.denies_pixel_capture(capture_excluded, defer_heavy, skip_expensive);
                                if !denied {
                                    let preview = capture_ring_thumbnail_if_due(
                                        &mut thumbnail_cadence, processor.as_ref(), &ring_buffer, &ring_context, thumbnail_throttle,
                                    ).await;
                                    match preview.analyze(
                                        &mut context_ocr, context_enabled, || super::analysis_invocation_guard::AnalysisGrant::bind(
                                            config_manager1.clone(), consent_manager1.clone(),
                                        ), || event_worker.invalidate(),
                                    ).await {
                                        PreviewOutcome::Captured(origin, reading) => {
                                            (sampled_at, focus_ocr_hint) = reading;
                                            tick_permit = Some(origin);
                                        }
                                        PreviewOutcome::Denied => denied = true,
                                        PreviewOutcome::Skipped => retry_ocr = context_enabled,
                                    }
                                }
                                if defer_heavy { bp.record_deferred_heavy_task(); }
                                let focus_threshold = if focus_mode.is_active() { 0.7 } else { 0.0 };
                                let capture_req = if denied { None } else {
                                    trigger.should_capture(&event).filter(|r| r.importance >= focus_threshold)
                                };
                                let force_post = !denied && ring_buffer.should_force_post_capture();
                                let need_permit = capture_req.is_some() || force_post || app_changed
                                    || (title_changed && detection_active.load(std::sync::atomic::Ordering::Relaxed));
                                if !denied && need_permit {
                                    denied = ring_context.denied(&ring_buffer).await;
                                    if !denied {
                                        if tick_permit.is_none() {
                                            tick_permit = processor.begin_capture(ctx.active_window.as_ref()).ok();
                                        }
                                        denied = tick_permit.as_ref().is_none_or(|p| p.check(CaptureAccess::CurrentScene).is_err());
                                    }
                                }
                                if denied {
                                    if !defer_heavy && !skip_expensive { ring_buffer.clear(); }
                                    tick_permit = None;
                                    focus_ocr_hint = None;
                                    context_ocr.discard();
                                    event_worker.invalidate();
                                }
                                if let Some(origin) = tick_permit.as_ref() {
                                    if let Some(mut capture_req) = capture_req {
                                        capture_req.window_bounds = window_bounds;
                                        capture_req.app_bundle_id = app_bundle_id.clone();
                                        capture_req.screen_scale_factor = crate::capture_scale::active_monitor_scale_factor(
                                            app_handle.as_ref(), window_bounds.as_ref(),
                                        );
                                        if let Some(ref fs) = frame_storage1 {
                                            super::monitor_phases::flush_pre_event(
                                                &ring_buffer, capture_req.importance, origin, fs.as_ref(),
                                            ).await;
                                        }
                                        let capture_policy = FrameCapturePolicy {
                                            permit: origin,
                                            pause: &capture_pause_state,
                                            pii_filter_level: config_snapshot.as_ref().map(|cfg| cfg.privacy.pii_filter_level).unwrap_or_default(),
                                            ocr_permitted: consent.ocr_processing,
                                        };
                                        let (hint, regions, frame_rgba) = handle_frame_capture(
                                            &capture_req, &processor, &frame_storage1, &sqlite1,
                                            &session1, &capture_policy, &event_tx_mon,
                                        ).await;
                                        if context_enabled && focus_ocr_hint.is_none() && app_changed {
                                            focus_ocr_hint = hint.filter(|t| !t.trim().is_empty());
                                        }
                                        super::monitor_phases::clear_capture_pixels(&mut last_frame_rgba, &mut last_ocr_regions);
                                        pixel_origin = None;
                                        if !regions.is_empty() && origin.check(CaptureAccess::Ocr).is_ok() {
                                            last_ocr_regions = regions;
                                            last_frame_rgba = frame_rgba;
                                            pixel_origin = Some(origin.clone());
                                        }
                                    } else if force_post {
                                        if let Some(ref fs) = frame_storage1 {
                                            super::monitor_phases::capture_post_event(
                                                processor.as_ref(), window_bounds.as_ref(), origin, fs.as_ref(),
                                            ).await;
                                        }
                                    }
                                }

                                let ctx_event = Event::Context(event);
                                let upload_storage_id = maekon_storage::sqlite::storage_event_id(&ctx_event);
                                let upload_provenance = egress1.bind_source_title(
                                    &upload_storage_id, &ctx_event, title_evidence.as_ref(),
                                );
                                let saved = storage1.save_event_with_upload_provenance(&ctx_event, upload_provenance.as_ref()).await;
                                if let Err(e) = sqlite1.increment_session_counters(&session1, 1, 0, 0).await {
                                    debug!("increment_session_counters failed: {e}");
                                }
                                match saved {
                                    Ok(true) => {
                                        if let Some(ref sink) = uploader1 {
                                            // #4803, #7946, #13404: evaluate live policy, enqueue Allow
                                            // with persisted id, retire Block once, keep Defer pending.
                                            super::network::recovery::publish_persisted_upload(
                                                &storage1,
                                                &sqlite1,
                                                sink,
                                                &egress1,
                                                upload_storage_id,
                                                ctx_event,
                                                upload_provenance.as_ref(),
                                            )
                                            .await;
                                        }
                                    }
                                    Ok(false) => {}
                                    Err(e) => warn!(err.code = %e.code(), "event save failure: {e}"),
                                }
                                // A deferred preview can authorize its own analysis only, never a new capture or write.
                                if retry_ocr && !denied {
                                    if let Some((captured_at, origin, text)) = context_ocr.resume().await {
                                        (sampled_at, tick_permit, focus_ocr_hint) = (captured_at, Some(origin), Some(text));
                                    }
                                }
                                if tick_permit.as_ref().is_none_or(|origin|
                                    origin.check(CaptureAccess::CurrentScene).is_err()
                                    || origin.check(CaptureAccess::Ocr).is_err()
                                ) {
                                    focus_ocr_hint = None;
                                    tick_permit = None;
                                }
                                if app_changed {
                                    if let Some(ref focus) = focus1 {
                                        // Independent own-field gates: app-usage aggregation follows
                                        // app_usage_analytics, while workflow patterns follow
                                        // activity_pattern_learning. Focus-session tracking remains
                                        // protected by the composite capture gate.
                                        let rule_suggestions = focus
                                            .on_app_switch_with_context(
                                                &app_name,
                                                &focus_window_title,
                                                focus_ocr_hint.as_deref(),
                                                &consent,
                                            )
                                            .await;
                                        // #5696: bridge rule suggestions (restore-context /
                                        // playbook) into the live queue so the overlay shows
                                        // them this session. notifier=None — the rules send
                                        // their own one-shot OS notification already.
                                        if !rule_suggestions.is_empty() {
                                            if let Some(q) = event_suggestion_queue1.as_ref() {
                                                // #7914: uniform gate seam — the
                                                // restore-context / playbook rule producer
                                                // now runs the SAME decision function.
                                                let rs_regime =
                                                    shared_regime.snapshot().regime;
                                                let rs_gates = super::helpers::relevance_gates(
                                                    scorer_for_gates.as_ref(),
                                                    rs_regime.as_ref(),
                                                    adaptive_trigger_state.as_ref(),
                                                );
                                                let rs_on_changed =
                                                    overlay_ref.as_ref().map(|o| {
                                                        let o = o.clone();
                                                        move |c: usize| {
                                                            o.emit_suggestions_changed(c)
                                                        }
                                                    });
                                                let rs_on_changed_ref: Option<
                                                    &(dyn Fn(usize) + Send + Sync),
                                                > = rs_on_changed
                                                    .as_ref()
                                                    .map(|f| f as &(dyn Fn(usize) + Send + Sync));
                                                let _ = super::helpers::enqueue_and_surface_with_capture_origin(
                                                    q,
                                                    rule_suggestions,
                                                    rs_gates,
                                                    rs_on_changed_ref,
                                                    None,
                                                    false,
                                                    focus_ocr_hint.as_ref().and(tick_permit.as_ref()).map(|p| p as &dyn super::analysis_invocation_guard::PublicationGuard),
                                                )
                                                .await;
                                            }
                                        }
                                    }

                                    // Event-driven LLM analysis on significant app switches.
                                    // E20-24 (#4816): mirror the periodic analysis loop's
                                    // server-coexistence guard (intelligence.rs) — suppress the
                                    // local queue push when the server has recently delivered SSE
                                    // suggestions, so server builds never inject competing local
                                    // suggestions into the SSE-fed queue. In OSS this is always a
                                    // no-op (no server ⇒ has_recent_server_suggestions == false).
                                }
                                if let Some(origin) = tick_permit.as_ref().filter(|_| analysis_enabled && (app_changed || focus_ocr_hint.is_some())) {
                                    #[cfg(feature = "local-suggestions")]
                                    let event_queue_for_push = {
                                        // #6083: offload the SYNCHRONOUS SqliteStorage
                                        // read off the monitor loop's tokio worker — it
                                        // takes the shared connection mutex and can park
                                        // under a concurrent VACUUM/optimize pass.
                                        let server_recent = match config_snapshot.as_ref().map(
                                            |cfg| cfg.analysis.server_coexistence_lookback_secs,
                                        ) {
                                            Some(lookback) => {
                                                let sqlite_coexist = sqlite1.clone();
                                                tokio::task::spawn_blocking(move || {
                                                    sqlite_coexist
                                                        .has_recent_server_suggestions(lookback)
                                                })
                                                .await
                                                .unwrap_or_else(|join_err| {
                                                    tracing::warn!(
                                                        "event coexistence check task panicked: {join_err}"
                                                    );
                                                    Ok(false) // fail-open
                                                })
                                                .unwrap_or(false)
                                            }
                                            None => false,
                                        };
                                        if server_recent {
                                            None
                                        } else {
                                            event_suggestion_queue1.as_ref()
                                        }
                                    };
                                    #[cfg(not(feature = "local-suggestions"))]
                                    let event_queue_for_push = event_suggestion_queue1.as_ref();
                                    // E20-26 (#4818): current regime for context-aware gating
                                    // of event-driven suggestions. Read from the shared state
                                    // (written at the end of the previous tick); `None` =>
                                    // pass-through. The owned clone keeps the borrow short.
                                    let regime = shared_regime.snapshot().regime;
                                    let acceptance = super::helpers::regime_acceptance_rate(regime.as_ref(), adaptive_trigger_state.as_ref());
                                    let scorer = scorer_for_gates.clone();
                                    let queue = event_queue_for_push.cloned();
                                    let provider = context_analyzer_now.clone();
                                    let storage = storage1.clone();
                                    let overlay = overlay_ref.clone();
                                    let notifier = notif1.clone();
                                    let focus_active = focus_mode.is_active();
                                    let config = config_manager1.clone();
                                    let manager = consent_manager1.clone();
                                    let app = app_name.clone();
                                    let title = focus_window_title.clone();
                                    #[cfg(feature = "local-suggestions")]
                                    let status_manager = event_suggestion_manager1.clone();
                                    event_worker.submit(origin.clone(), manager.clone(), config.clone(), sampled_at, move |permit| async move {
                                        let gates = super::helpers::RelevanceGates {
                                            scorer: scorer.as_ref(), regime: regime.as_ref(), regime_acceptance_rate: acceptance,
                                        };
                                        let changed = overlay.map(|o| move |c: usize| o.emit_suggestions_changed(c));
                                        let status = handle_event_analysis_with_capture_origin(
                                            &provider, &storage, &app, &title, focus_ocr_hint.as_deref(),
                                            manager.as_ref(), config.as_ref(), false, queue.as_ref(), gates,
                                            changed.as_ref().map(|f| f as &(dyn Fn(usize) + Send + Sync)),
                                            notifier.as_ref(), focus_active, Some(&permit),
                                        ).await;
                                        #[cfg(feature = "local-suggestions")]
                                        if let Some(manager) = status_manager {
                                            if permit.check(CaptureAccess::Ocr).is_ok() {
                                                manager.record_local_analysis(status).await;
                                            }
                                        }
                                        #[cfg(not(feature = "local-suggestions"))]
                                        let _ = status;
                                    });
                                }

                                // ── Take input snapshot once for both pipelines ──
                                let input_snap = monitor_input_snapshot(
                                    &input_collector,
                                    consent.input_activity,
                                );

                                if pixel_origin.as_ref().is_some_and(|p| p.check(CaptureAccess::Ocr).is_err()) {
                                    super::monitor_phases::clear_capture_pixels(&mut last_frame_rgba, &mut last_ocr_regions);
                                    pixel_origin = None;
                                    last_gui_summary = None;
                                }
                                // ── Adaptive tiered-memory pipeline ──
                                // Feed GUI summary from the previous cycle (N-1) into
                                // the current analysis tick (N).
                                if let Some(ref mut ts) = adaptive_trigger_state {
                                    // Live PII level so the source-masked content label
                                    // (review4 F6) tracks runtime privacy-level changes.
                                    let content_pii_level = config_snapshot
                                        .as_ref()
                                        .map(|cfg| cfg.privacy.pii_filter_level)
                                        .unwrap_or_default();
                                    super::super::analysis_pipeline::run_analysis_tick(
                                        ts,
                                        &app_name,
                                        &focus_window_title,
                                        &prev_app,
                                        app_changed,
                                        &input_snap,
                                        last_gui_summary.as_ref(),
                                        last_focused_element.as_ref(),
                                        &storage1,
                                        content_pii_level,
                                    ).await;
                                }
                                // Update ContextAnalyzer with current segment stats
                                // so that analyze() includes segment context in LLM prompts.
                                if let (Some(ref ts), Some(ref analyzer)) = (&adaptive_trigger_state, &context_analyzer_now) {
                                    let stats = build_segment_stats_snapshot(ts);
                                    analyzer.set_segment_stats(stats).await;
                                }
                                // Update accessibility text for LLM context enrichment.
                                // Scrub argument-borne secrets (API keys, bearer tokens,
                                // passwords, connection-string userinfo) before this raw
                                // extracted text reaches the LLM payload: the PII floor
                                // masks email/phone but NOT secrets at the Basic level
                                // where accessibility text is exposed. (review4 F4 sibling)
                                if let Some(ref analyzer) = context_analyzer_now {
                                    let a11y_text = last_focused_element.as_ref()
                                        .and_then(|fe| fe.extracted_text.clone())
                                        .map(|t| maekon_analysis::terminal_detector::scrub_text_secrets(&t));
                                    analyzer.set_accessibility_text(a11y_text).await;
                                }

                                // Write current regime state for cross-loop sharing (C1).
                                // E20-26 (#4818): resolve the full owned `Regime` from the
                                // regime manager so regime-aware consumers (local-suggestion
                                // filter, coaching) can read name/auto_label. `None` when no
                                // regime is classified — consumers pass suggestions through.
                                let current_regime_owned = adaptive_trigger_state.as_ref().and_then(|ts| {
                                    ts.current_regime_id.as_deref().and_then(|id| {
                                        let mgr = ts.regime_manager.lock();
                                        let regimes = mgr.all_regimes();
                                        // Prefer the Active entry for this id (review4 F3
                                        // defense-in-depth): under a duplicate-id condition a
                                        // stale Inactive entry must not publish the wrong
                                        // regime label/centroid into SharedRegimeState.
                                        regimes
                                            .iter()
                                            .find(|r| {
                                                r.regime_id == id
                                                    && r.status
                                                        == maekon_core::models::tiered_memory::RegimeStatus::Active
                                            })
                                            .or_else(|| regimes.iter().find(|r| r.regime_id == id))
                                            .cloned()
                                    })
                                });
                                shared_regime.update(current_regime_owned.as_ref(), &app_name);

                                // Consume the GUI summary after feeding it to the analysis pipeline
                                last_gui_summary = None;

                                // ── GUI Activity Intelligence pipeline ──
                                if tick_perm.screen_content_permitted {
                                    if let Some(ref mut ts) = adaptive_trigger_state {
                                    if let Some(ref mut gui_state) = ts.gui_pipeline_state {
                                        let parsed_content_label = ts
                                            .title_bar_parser
                                            .parse(&app_name, &focus_window_title)
                                            .map(|c| c.content_label)
                                            .unwrap_or_default();

                                        let recent_shortcuts = monitor_recent_shortcuts(
                                            &input_collector,
                                            consent.input_activity,
                                        );

                                        let (fs, fw, fh) = last_frame_rgba.as_ref().map_or((None, 0, 0), |(r, w, h)| (Some(r.as_slice()), *w, *h));
                                        let gui_summary = super::super::gui_pipeline::run_gui_tick(
                                            gui_state, &last_ocr_regions, &input_snap, &recent_shortcuts,
                                            &app_name, &focus_window_title, &parsed_content_label,
                                            last_focused_element.as_ref(), fs, fw, fh,
                                        ).await;

                                        if gui_summary.is_some() {
                                            last_gui_summary = gui_summary;
                                        }

                                        // Persist GUI interaction to SQLite (V13 table)
                                        if input_snap.mouse.click_count > 0 {
                                            // F-PF-19: save_gui_interaction is a sync SQLite write, so offload it via
                                            // spawn_blocking to avoid blocking the tokio worker thread.
                                            // Capture NewGuiInteraction's lifetime fields as owned Strings.
                                            let event_id = uuid::Uuid::new_v4().to_string();
                                            let timestamp_str = chrono::Utc::now().to_rfc3339();
                                            let app_name_owned = app_name.clone();
                                            let sqlite_gui = sqlite1.clone();

                                            tokio::task::spawn_blocking(move || {
                                                let input = maekon_core::models::storage_records::NewGuiInteraction {
                                                    event_id: &event_id,
                                                    timestamp: &timestamp_str,
                                                    interaction_type: "Click",
                                                    app_name: &app_name_owned,
                                                    type_confidence: 1.0,
                                                };
                                                if let Err(e) = sqlite_gui.save_gui_interaction(&input) {
                                                    tracing::warn!("GUI interaction save failure: {e}");
                                                }
                                            });
                                        }

                                        // LLM feedback: process uncertain GUI elements periodically
                                        // #4798: in battery-saver mode, skip GUI-LLM feedback (a remote LLM call).
                                        gui_state.feedback_tick_counter += 1;
                                            if !skip_expensive && gui_state.feedback_tick_counter >= 30 && !gui_state.uncertain_queue.is_empty() {
                                                gui_state.feedback_tick_counter = 0;
                                                if let Some(ref p) = coaching_analysis_provider {
                                                    super::super::gui_pipeline::process_gui_feedback(gui_state, p.as_ref(), gui_feedback_pii_san.as_ref(), gui_feedback_pii_level(&config_manager1)).await;
                                                }
                                            }
                                        }
                                    }
                                }

                                // ── Heatmap aggregation + goal progress ──
                                emit_heatmap_and_goals(
                                    &mut adaptive_trigger_state,
                                    &input_snap,
                                    &overlay_ref,
                                    &coaching_engine_ref,
                                ).await;
                                let indicator_visible_for_tick = app_handle
                                    .as_ref()
                                    .and_then(|app| {
                                        app.try_state::<crate::runtime_state::AppState>()
                                    })
                                    .map(|state| {
                                        state.indicator_visible.load(
                                            std::sync::atomic::Ordering::Relaxed,
                                        )
                                    })
                                    .unwrap_or(true);
                                emit_pointer_context_highlight(
                                    &mut pointer_context_state,
                                    &input_snap,
                                    &overlay_ref,
                                    paused,
                                    indicator_visible_for_tick,
                                );

                                // ── Coaching evaluation (Phase 1) ──
                                // A4: Skip coaching when focus mode active
                                if !focus_mode.is_active() {
                                if let Some(ref coaching) = coaching_engine_ref {
                                    let regime_id_for_coaching: Option<&str> =
                                        adaptive_trigger_state.as_ref().and_then(|ts| {
                                            ts.current_regime_id.as_deref()
                                        });
                                    // #7480: coaching consumers key on the HUMAN
                                    // regime label (name > auto_label), not the
                                    // opaque positional id ("regime-N"). Derive it
                                    // from the regime already resolved above for
                                    // SharedRegimeState so profile matching, goal +
                                    // habit tracking and the LLM personalization
                                    // prompt see a semantic label. `None` when no
                                    // regime is classified this tick.
                                    let regime_label_for_coaching: Option<&str> =
                                        current_regime_owned.as_ref().map(|r| {
                                            r.name.as_deref().unwrap_or(r.auto_label.as_str())
                                        });
                                    let drift_detected = adaptive_trigger_state
                                        .as_ref()
                                        .map(|ts| ts.last_drift_detected.swap(false, std::sync::atomic::Ordering::Relaxed))
                                        .unwrap_or(false);

                                    let ctx = CoachingEvalContext {
                                        coaching_engine: coaching,
                                        overlay: &overlay_ref,
                                        notifier: &notif1,
                                        coaching_storage: &coaching_storage_ref,
                                        scheduler_storage: &sqlite1,
                                        analysis_provider: &coaching_analysis_provider,
                                        regime_id: regime_id_for_coaching,
                                        regime_label: regime_label_for_coaching,
                                        prev_app: prev_app.as_deref(),
                                        drift_detected,
                                        poll_secs: poll.as_secs(),
                                        pii_sanitizer: &coaching_pii_sanitizer,
                                        pii_level: super::coaching_helper::resolve_pii_level(config_snapshot.as_deref()),
                                    };
                                    super::coaching_helper::evaluate_and_deliver(&ctx, &mut coaching_tick_state).await;
                                }
                                } // end A4: focus_mode coaching guard

                                // ── Detection overlay: re-analyze on window change ──
                                // #7909: analyze_scene captures the current screen, so it is
                                // gated like every other capture surface of this tick.
                                if let Some(origin) = tick_permit.as_ref() {
                                    let scene_finder_ref = scene_finder_slot
                                        .as_ref()
                                        .and_then(|slot| slot.get().cloned());
                                    let show = overlay_ref.clone().map(|o| move |scene| async move { o.emit_detection_scene(&scene).await });
                                    super::detection_helper::maybe_reanalyze_detection(
                                        &detection_active, app_changed, title_changed,
                                        &scene_finder_ref, show, origin,
                                    );
                                }

                                super::vision_helper::log_ring_buffer_evictions(&ring_buffer);

                                // ── Periodic frame retention enforcement ──
                                if last_retention_check.elapsed() >= super::helpers::FRAME_RETENTION_INTERVAL {
                                    last_retention_check = Instant::now();
                                    if let Some(ref fs) = frame_storage1 {
                                        super::helpers::enforce_frame_retention(fs.as_ref()).await;
                                    }
                                }

                                prev_window_title = Some(focus_window_title);
                                prev_app = Some(app_name);
                            }
                            Err(e) => {
                                event_worker.invalidate();
                                context_ocr.discard();
                                ring_buffer.clear();
                                warn!("context collect failure: {e}");
                            }
                        }
                    }
                    _ = shutdown_rx.changed() => {
                        info!("monitoring ended");
                        break;
                    }
                }
            }
        })
    }
}

fn empty_monitor_input_snapshot() -> InputActivityEvent {
    InputActivityEvent {
        timestamp: Utc::now(),
        period_secs: 1,
        mouse: MouseActivity::default(),
        keyboard: KeyboardActivity::default(),
        app_name: String::new(),
        keystroke_profile: None,
    }
}

fn monitor_input_snapshot(
    input_collector: &InputActivityCollector,
    input_activity_allowed: bool,
) -> InputActivityEvent {
    if input_activity_allowed {
        input_collector.take_snapshot()
    } else {
        empty_monitor_input_snapshot()
    }
}

fn monitor_recent_shortcuts(
    input_collector: &InputActivityCollector,
    input_activity_allowed: bool,
) -> Vec<String> {
    if input_activity_allowed {
        input_collector.take_recent_shortcuts()
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_input_helpers_do_not_drain_without_input_activity_consent() {
        let collector = InputActivityCollector::new();
        collector.record_click();
        collector.record_scroll();
        collector.record_shortcut_name("Cmd+S");

        let blocked_snapshot = monitor_input_snapshot(&collector, false);
        let blocked_shortcuts = monitor_recent_shortcuts(&collector, false);

        assert_eq!(blocked_snapshot.mouse.click_count, 0);
        assert_eq!(blocked_snapshot.mouse.scroll_count, 0);
        assert_eq!(blocked_snapshot.keyboard.total_keystrokes, 0);
        assert!(blocked_shortcuts.is_empty());

        let retained_snapshot = collector.take_snapshot();
        let retained_shortcuts = collector.take_recent_shortcuts();

        assert_eq!(retained_snapshot.mouse.click_count, 1);
        assert_eq!(retained_snapshot.mouse.scroll_count, 1);
        assert_eq!(retained_snapshot.keyboard.total_keystrokes, 1);
        assert_eq!(retained_shortcuts, vec!["Cmd+S".to_string()]);
    }

    #[test]
    fn monitor_input_helpers_drain_when_input_activity_consent_is_granted() {
        let collector = InputActivityCollector::new();
        collector.record_click();
        collector.record_shortcut_name("Cmd+S");

        let allowed_snapshot = monitor_input_snapshot(&collector, true);
        let allowed_shortcuts = monitor_recent_shortcuts(&collector, true);

        assert_eq!(allowed_snapshot.mouse.click_count, 1);
        assert_eq!(allowed_snapshot.keyboard.total_keystrokes, 1);
        assert_eq!(allowed_shortcuts, vec!["Cmd+S".to_string()]);

        let drained_snapshot = collector.take_snapshot();
        let drained_shortcuts = collector.take_recent_shortcuts();

        assert_eq!(drained_snapshot.mouse.click_count, 0);
        assert_eq!(drained_snapshot.keyboard.total_keystrokes, 0);
        assert!(drained_shortcuts.is_empty());
    }
}
