use maekon_core::models::focused_element::FocusedElementInfo;
use maekon_core::models::gui::{HighlightRequest, HighlightTarget};
use maekon_core::models::intent::ElementBounds;
use maekon_core::models::ui_scene::UiScene;
use maekon_core::ports::element_finder::ElementFinder;
use maekon_core::ports::overlay_driver::OverlayDriver;
use maekon_core::ports::vision::{CaptureAccess, CapturePermit};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Semaphore;
use tracing::debug;

// Concurrency cap for OCR re-analysis: 1
//
// Spawning an OCR task on every app/title change at the 1-second monitor tick
// would let tasks accumulate without bound during rapid window switching. Only
// the most recent scene is meaningful, so cap=1 and skip the rest. Applies the
// same const_new + RAII pattern as segment.rs LLM_SUMMARY_SEMAPHORE (cap=4).
pub(super) static DETECTION_OCR_SEMAPHORE: Semaphore = Semaphore::const_new(1);

// ── Focus highlight state carried across ticks ──────────────────────

/// Debounce threshold: element must remain stable for this many consecutive
/// ticks before the highlight overlay is updated.
const DEBOUNCE_TICKS: u32 = 2;

/// Mutable state for focus-highlight debouncing.
pub(super) struct FocusHighlightState {
    /// Currently displayed element key (role, label).
    pub prev_key: Option<(String, String)>,
    pub last_handle_id: Option<String>,
    /// Candidate element key waiting to stabilize.
    pending_key: Option<(String, String)>,
    /// How many consecutive ticks the pending_key has been the same.
    stable_ticks: u32,
}

impl FocusHighlightState {
    pub fn new() -> Self {
        Self {
            prev_key: None,
            last_handle_id: None,
            pending_key: None,
            stable_ticks: 0,
        }
    }
}

// ── Focus highlight update ──────────────────────────────────────────

/// Update the focus highlight overlay after an accessibility extraction
/// succeeds.  Returns the new `FocusedElementInfo` to store.
pub(super) async fn update_focus_highlight(
    info: Option<FocusedElementInfo>,
    state: &mut FocusHighlightState,
    overlay_driver: &Option<Arc<dyn OverlayDriver>>,
) -> Option<FocusedElementInfo> {
    let current_key = info.as_ref().and_then(|fe| {
        fe.position.filter(|p| p.width > 0.0 && p.height > 0.0)?;
        Some((fe.role.clone(), fe.label.clone().unwrap_or_default()))
    });

    // Debounce: require element to be stable for DEBOUNCE_TICKS before updating overlay
    if current_key == state.prev_key {
        // Already displaying this element — reset pending
        state.pending_key = None;
        state.stable_ticks = 0;
        return info;
    }

    if current_key == state.pending_key {
        state.stable_ticks += 1;
    } else {
        state.pending_key = current_key.clone();
        state.stable_ticks = 1;
    }

    if state.stable_ticks < DEBOUNCE_TICKS {
        // Not yet stable — don't update overlay
        return info;
    }

    // Element has been stable for enough ticks — update overlay
    if let Some(ref driver) = overlay_driver {
        // Clear previous highlight first
        if let Some(ref prev_id) = state.last_handle_id {
            if let Err(e) = driver.clear_highlights(prev_id).await {
                debug!("focus highlight clear failed: {e}");
            }
            state.last_handle_id = None;
        }

        // Show new highlight if element has valid bounds
        if let Some(ref fe) = info {
            if let Some(ref pos) = fe.position {
                if pos.width > 0.0 && pos.height > 0.0 {
                    let req = HighlightRequest {
                        session_id: String::new(),
                        scene_id: String::new(),
                        targets: vec![HighlightTarget {
                            candidate_id: "ax-focus".to_string(),
                            bbox_abs: ElementBounds {
                                x: pos.x as i32,
                                y: pos.y as i32,
                                width: pos.width as u32,
                                height: pos.height as u32,
                            },
                            color: "#0d9488".to_string(),
                            label: fe.label.clone(),
                        }],
                    };
                    match driver.show_highlights(req).await {
                        Ok(handle) => {
                            state.last_handle_id = Some(handle.handle_id);
                        }
                        Err(e) => {
                            debug!("focus highlight show failed: {e}");
                        }
                    }
                }
            }
        }
    }
    state.prev_key = current_key;
    state.pending_key = None;
    state.stable_ticks = 0;

    info
}

/// Clear highlight state when accessibility extraction fails.
pub(super) async fn clear_focus_highlight(
    state: &mut FocusHighlightState,
    overlay_driver: &Option<Arc<dyn OverlayDriver>>,
) {
    if state.prev_key.is_some() {
        if let Some(ref driver) = overlay_driver {
            if let Some(ref prev_id) = state.last_handle_id {
                if let Err(e) = driver.clear_highlights(prev_id).await {
                    debug!("clear_highlights failed: {e}");
                }
            }
        }
        state.last_handle_id = None;
        state.prev_key = None;
    }
}

// ── Detection re-analysis ───────────────────────────────────────────

/// Re-analyze the current scene when the detection overlay is active and
/// the foreground app or window title changed. Spawns the analysis in a
/// background task so the monitor loop is not blocked. `show` receives the
/// scene only while `origin` still covers the window it was read from.
pub(super) fn maybe_reanalyze_detection<S, Shown>(
    detection_active: &AtomicBool,
    app_changed: bool,
    title_changed: bool,
    scene_finder: &Option<Arc<dyn ElementFinder>>,
    show: Option<S>,
    origin: &CapturePermit,
) where
    S: FnOnce(UiScene) -> Shown + Send + 'static,
    Shown: Future<Output = ()> + Send,
{
    if !detection_active.load(Ordering::Relaxed) {
        return;
    }
    if !app_changed && !title_changed {
        return;
    }
    if let (Some(finder), Some(show)) = (scene_finder, show) {
        // DETECTION_OCR_SEMAPHORE: limit to 1 concurrent OCR.
        // If analysis is already in progress, skip the current tick — only the
        // latest scene is meaningful.
        match DETECTION_OCR_SEMAPHORE.try_acquire() {
            Ok(permit) => {
                let finder = finder.clone();
                let origin = origin.clone();
                tokio::spawn(async move {
                    // The permit is released automatically when this closure ends (RAII).
                    let _permit = permit;
                    let current = || {
                        origin.check(CaptureAccess::CurrentScene).is_ok()
                            && origin.check(CaptureAccess::Ocr).is_ok()
                    };
                    if !current() {
                        return;
                    }
                    match finder.analyze_scene(None, None).await {
                        Ok(_) if !current() => {}
                        Ok(scene) => show(scene).await,
                        Err(e) => {
                            debug!("detection re-analysis on window change failed: {e}");
                        }
                    }
                });
            }
            Err(_) => {
                // OCR already in progress — once the previous analysis finishes,
                // it will be retried with the latest scene.
                debug!("DETECTION_OCR_SEMAPHORE exhausted, skipping reanalysis");
            }
        }
    }
}

// ── Tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use maekon_core::error::CoreError;
    use maekon_core::models::intent::UiElement;
    use maekon_core::ports::vision::{capture_denied, CaptureGuard};
    use serial_test::serial;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    /// Loses one kind of access, before or during the scene analysis.
    #[derive(Default)]
    struct Window(Mutex<Option<CaptureAccess>>);

    impl CaptureGuard for Window {
        fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
            let lost = *self.0.lock().unwrap();
            match (lost, access) {
                (Some(CaptureAccess::CurrentScene), CaptureAccess::CurrentScene)
                | (Some(CaptureAccess::Ocr), CaptureAccess::Ocr) => {
                    Err(capture_denied("synthetic window closed"))
                }
                _ => Ok(()),
            }
        }
    }

    struct Finder {
        window: Arc<Window>,
        lost_during: Option<CaptureAccess>,
        calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl ElementFinder for Finder {
        async fn find_element(
            &self,
            _: Option<&str>,
            _: Option<&str>,
            _: Option<&ElementBounds>,
        ) -> Result<Vec<UiElement>, CoreError> {
            panic!("re-analysis reads the whole scene")
        }

        async fn analyze_scene(
            &self,
            _: Option<&str>,
            _: Option<&str>,
        ) -> Result<UiScene, CoreError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.lost_during.is_some() {
                *self.window.0.lock().unwrap() = self.lost_during;
            }
            Ok(UiScene {
                schema_version: "test".into(),
                scene_id: "synthetic".into(),
                app_name: None,
                screen_id: None,
                captured_at: chrono::Utc::now(),
                screen_width: 1,
                screen_height: 1,
                elements: Vec::new(),
            })
        }

        fn name(&self) -> &str {
            "synthetic-scene"
        }
    }

    /// Returns how many scenes were analyzed and how many were shown.
    async fn reanalyze(
        (active, app_changed, title_changed): (bool, bool, bool),
        lost_before: Option<CaptureAccess>,
        lost_during: Option<CaptureAccess>,
    ) -> (usize, usize) {
        let window = Arc::new(Window(Mutex::new(lost_before)));
        let finder = Arc::new(Finder {
            window: window.clone(),
            lost_during,
            calls: AtomicUsize::new(0),
        });
        let shown = Arc::new(AtomicUsize::new(0));
        let count = shown.clone();
        maybe_reanalyze_detection(
            &AtomicBool::new(active),
            app_changed,
            title_changed,
            &Some(finder.clone() as Arc<dyn ElementFinder>),
            Some(move |scene: UiScene| async move {
                assert_eq!(scene.scene_id, "synthetic");
                count.fetch_add(1, Ordering::SeqCst);
            }),
            &CapturePermit::new(window),
        );
        // The background task holds the only slot until it has finished.
        drop(DETECTION_OCR_SEMAPHORE.acquire().await.unwrap());
        (
            finder.calls.load(Ordering::SeqCst),
            shown.load(Ordering::SeqCst),
        )
    }

    #[tokio::test]
    #[serial(detection_ocr)]
    async fn a_changed_window_is_analyzed_only_while_the_overlay_is_active() {
        for (trigger, expected) in [
            ((true, true, false), (1, 1)),
            ((true, false, true), (1, 1)),
            ((true, false, false), (0, 0)),
            ((false, true, true), (0, 0)),
        ] {
            assert_eq!(
                reanalyze(trigger, None, None).await,
                expected,
                "{trigger:?}"
            );
        }
    }

    #[tokio::test]
    #[serial(detection_ocr)]
    async fn a_lost_permit_stops_the_analysis_and_hides_its_late_result() {
        let changed = (true, true, true);
        for lost in [CaptureAccess::CurrentScene, CaptureAccess::Ocr] {
            let before = reanalyze(changed, Some(lost), None).await;
            assert_eq!(before, (0, 0), "{lost:?} lost before the analysis");
            let during = reanalyze(changed, None, Some(lost)).await;
            assert_eq!(during, (1, 0), "{lost:?} lost during the analysis");
        }
    }

    /// Verify DETECTION_OCR_SEMAPHORE cap=1.
    ///
    /// - After acquiring 1 permit, a 2nd try_acquire must return Err (enters the
    ///   skip path).
    /// - After dropping the first permit, re-acquisition must succeed (confirms
    ///   RAII release).
    /// Same pattern as segment.rs llm_summary_semaphore_caps_at_four.
    #[tokio::test]
    #[serial(detection_ocr)]
    async fn test_detection_ocr_semaphore_skips_concurrent() {
        // cap=1, so the first permit acquisition succeeds.
        let p1 = DETECTION_OCR_SEMAPHORE
            .try_acquire()
            .expect("first permit acquisition failed — the cap=1 semaphore should be empty");

        // The second acquisition must fail (OCR skip path).
        assert!(
            matches!(
                DETECTION_OCR_SEMAPHORE.try_acquire(),
                Err(tokio::sync::TryAcquireError::NoPermits)
            ),
            "try_acquire on an exhausted semaphore must return TryAcquireError::NoPermits"
        );

        // Drop the permit → re-acquisition possible after RAII release.
        drop(p1);

        // Pin: after the permit is dropped the next try_acquire must succeed,
        // proving RAII release restores the cap-1 semaphore to a free state.
        let _reacquired = DETECTION_OCR_SEMAPHORE
            .try_acquire()
            .expect("semaphore must have a free slot after permit is dropped (RAII release)");
    }
}
