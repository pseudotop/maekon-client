use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use maekon_core::config::AppConfig;
use maekon_core::consent::ConsentPermissions;
use maekon_core::error::CoreError;
use maekon_core::models::context::WindowBounds;
use maekon_core::models::focused_element::{AccessibilityElement, ElementRect};
use maekon_core::models::frame::ImagePayload;
use maekon_core::ports::consent_manager::ConsentGate;
use maekon_core::ports::vision::{CaptureAccess, CapturePermit, CaptureRequest};
use std::sync::atomic::Ordering;
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
use tauri::command;

use crate::ipc_error::IpcError;
use crate::runtime_state::AppState;

mod types;
pub use types::*;

#[cfg(target_os = "macos")]
static AX_FOCUS_OBSERVER: OnceLock<
    parking_lot::Mutex<Option<maekon_vision::accessibility::FocusObserverHandle>>,
> = OnceLock::new();

impl From<ElementRect> for ElementRectDto {
    fn from(rect: ElementRect) -> Self {
        Self {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
        }
    }
}

impl From<AccessibilityElement> for AccessibilityTreeElementDto {
    fn from(element: AccessibilityElement) -> Self {
        Self {
            role: element.role,
            label: non_empty_label(element.label),
            bounds: element.bounds.map(ElementRectDto::from),
        }
    }
}

fn non_empty_label(label: String) -> Option<String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn requested_app_matches(
    requested_app_name: Option<&str>,
    active_app_name: &str,
    active_app_bundle_id: Option<&str>,
) -> bool {
    let Some(requested) = requested_app_name else {
        return true;
    };
    let requested = requested.trim();
    if requested.is_empty() {
        return true;
    }

    active_app_name.eq_ignore_ascii_case(requested)
        || active_app_bundle_id
            .map(|bundle_id| bundle_id.eq_ignore_ascii_case(requested))
            .unwrap_or(false)
}

fn core_error_parts(error: CoreError) -> (String, String) {
    let code = error.code().to_string();
    let message = error.to_string();
    (code, message)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ManualCaptureGateError {
    WindowBoundsRequired,
    CaptureDisabled,
    ScreenCaptureConsentMissing,
    PrivacyModeActive,
    CapturePaused,
    ExcludedApp,
    PrivacyGateBlocked,
}

impl ManualCaptureGateError {
    fn message(self) -> &'static str {
        match self {
            Self::WindowBoundsRequired => {
                "Manual capture requires focused-window bounds; primary-monitor fallback is blocked"
            }
            Self::CaptureDisabled => "Manual capture blocked because screen capture is disabled",
            Self::ScreenCaptureConsentMissing => {
                "Manual capture blocked because screen capture consent is missing"
            }
            Self::PrivacyModeActive => "Manual capture blocked because Privacy Mode is active",
            Self::CapturePaused => "Manual capture blocked because capture is paused",
            Self::ExcludedApp => {
                "Manual capture blocked because the active app is excluded by privacy settings"
            }
            Self::PrivacyGateBlocked => {
                "Manual capture blocked by active-hours, tracking-schedule, or power privacy gate"
            }
        }
    }
}

impl From<ManualCaptureGateError> for IpcError {
    fn from(error: ManualCaptureGateError) -> Self {
        IpcError::new("permission.permission_denied", error.message())
    }
}

pub(crate) fn manual_capture_permissions(state: &AppState) -> ConsentPermissions {
    // ConsentGate is fail-closed both on a stale (Expired/UpdateRequired)
    // consent record AND on a missing ConsentManager (#7728).
    ConsentGate::from_ref(state.capture.consent_manager.as_ref()).permissions_snapshot()
}

/// Title kept with a manual capture: masked, or empty without title consent.
fn recorded_title(config: &AppConfig, permissions: &ConsentPermissions, title: &str) -> String {
    if permissions.window_title_collection {
        maekon_vision::privacy::sanitize_title_with_level(title, config.privacy.pii_filter_level)
    } else {
        String::new()
    }
}

/// Own-field gate (#4802): gates the OCR text of a manual capture on the
/// ocr_processing consent.
///
/// If `ocr_permitted` (= `permissions.ocr_processing`) is true, the extracted OCR
/// text is returned as-is; if false, it is discarded as None. This is a consent
/// field separate from image capture (screen_capture), so when only screen_capture
/// is granted, no OCR text leaks.
fn gate_manual_ocr_text(ocr_text: Option<String>, ocr_permitted: bool) -> Option<String> {
    if ocr_permitted {
        ocr_text
    } else {
        None
    }
}

/// Picture and OCR text of a manual capture. A screen whose text was not read arrives as a
/// small picture (#14609), which is kept like any other.
fn manual_picture(
    payload: Option<&ImagePayload>,
    ocr_permitted: bool,
) -> (Option<Vec<u8>>, Option<String>) {
    match payload {
        Some(ImagePayload::Full { data, ocr_text, .. }) => (
            BASE64.decode(data).ok(),
            gate_manual_ocr_text(ocr_text.clone(), ocr_permitted),
        ),
        Some(ImagePayload::Thumbnail { data, .. }) => (BASE64.decode(data).ok(), None),
        _ => (None, None),
    }
}

/// Own-field gate (#4802): gates the OCR region text of scene analysis on the
/// ocr_processing consent.
///
/// `analyze_current_scene` returns the frame's `ocr_regions` (per-region extracted
/// text) as-is, and this text also flows into gui_elements labels and the work_type
/// classification sample. Just as `trigger_manual_capture` gates the single OCR text
/// via `gate_manual_ocr_text`, when ocr_processing is not granted all extracted OCR
/// regions are discarded (empty Vec) so that no OCR text leaks when only
/// screen_capture is granted.
fn gate_scene_ocr_regions(regions: Vec<OcrRegionDto>, ocr_permitted: bool) -> Vec<OcrRegionDto> {
    if ocr_permitted {
        regions
    } else {
        Vec::new()
    }
}

fn capture_policy_privacy_gate(
    config: &AppConfig,
    permissions: &ConsentPermissions,
    capture_paused: bool,
    active_target: Option<(&str, &str)>,
) -> Result<(), ManualCaptureGateError> {
    if !config.vision.capture_enabled {
        return Err(ManualCaptureGateError::CaptureDisabled);
    }
    if !permissions.screen_capture {
        return Err(ManualCaptureGateError::ScreenCaptureConsentMissing);
    }
    if config.vision.privacy_mode {
        return Err(ManualCaptureGateError::PrivacyModeActive);
    }
    if capture_paused {
        return Err(ManualCaptureGateError::CapturePaused);
    }
    // #7909 (T1.1): the exclusion policy applies at capture time, and the manual
    // IPC surfaces (manual capture / scene analysis / AX tree) are capture
    // surfaces — user-initiated does not override "excluded from capture".
    if let Some((app_name, window_title)) = active_target {
        if maekon_vision::privacy::should_exclude_by_policy(&config.privacy, app_name, window_title)
        {
            return Err(ManualCaptureGateError::ExcludedApp);
        }
    }

    if crate::scheduler::capture_permitted_now(config, permissions, capture_paused) {
        Ok(())
    } else {
        Err(ManualCaptureGateError::PrivacyGateBlocked)
    }
}

fn manual_capture_privacy_gate(
    config: &AppConfig,
    permissions: &ConsentPermissions,
    capture_paused: bool,
    window_bounds: Option<&WindowBounds>,
    app_name: &str,
    window_title: &str,
) -> Result<(), ManualCaptureGateError> {
    if window_bounds.is_none() {
        return Err(ManualCaptureGateError::WindowBoundsRequired);
    }
    capture_policy_privacy_gate(
        config,
        permissions,
        capture_paused,
        Some((app_name, window_title)),
    )
}

// macOS-only AX observer teardown; no-op on non-macOS hosts.
#[mutants::skip]
pub(crate) fn stop_ax_focus_observer_if_running() {
    #[cfg(target_os = "macos")]
    {
        let mut slot = ax_focus_observer_slot().lock();
        if let Some(mut handle) = slot.take() {
            handle.stop();
        }
    }
}

#[cfg(target_os = "macos")]
fn ax_focus_observer_slot(
) -> &'static parking_lot::Mutex<Option<maekon_vision::accessibility::FocusObserverHandle>> {
    AX_FOCUS_OBSERVER.get_or_init(|| parking_lot::Mutex::new(None))
}

// Live desktop screen capture IPC; policy gates are mutation-tested directly.
#[mutants::skip]
#[command]
pub async fn trigger_manual_capture(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<ManualCaptureResponse, IpcError> {
    let frame_processor = state
        .capture
        .frame_processor
        .as_ref()
        .ok_or_else(|| IpcError::new("service.unavailable", "Capture not available"))?;

    // Get current window context for CaptureRequest
    let monitor =
        state.capture.activity_monitor.as_ref().ok_or_else(|| {
            IpcError::new("service.unavailable", "Activity monitor not available")
        })?;
    let window = monitor
        .collect_context()
        .await
        .map_err(IpcError::from)?
        .active_window
        .ok_or(ManualCaptureGateError::WindowBoundsRequired)?;
    let app_name = window.app_name.clone();
    let window_bounds = window.bounds;
    let app_bundle_id = window.app_bundle_id.clone();
    let window_title = window.title.clone();
    let config = state.live_config();
    let permissions = manual_capture_permissions(&state);
    manual_capture_privacy_gate(
        &config,
        &permissions,
        state.capture_paused.load(Ordering::Relaxed),
        window_bounds.as_ref(),
        &app_name,
        &window_title,
    )?;

    let permit = frame_processor.begin_capture(Some(&window))?;
    let window_title = recorded_title(&config, &permissions, &window_title);
    let request = CaptureRequest {
        trigger_type: "manual".to_string(),
        importance: 1.0,
        app_name,
        window_title,
        monitor_id: None,
        app_bundle_id,
        window_bounds,
        // #8054 P2-1: HiDPI scale of the active window's monitor so OCR regions
        // align with logical overlay/GUI coordinates.
        screen_scale_factor: crate::capture_scale::active_monitor_scale_factor(
            Some(&app),
            window_bounds.as_ref(),
        ),
        ocr_processing_permitted: permissions.ocr_processing,
    };

    let frame = frame_processor
        .capture_authorized(&request, &permit)
        .await
        .map_err(IpcError::from)?;

    // Extract image data + OCR text via pattern matching (ImagePayload is an enum).
    // EdgeFrameProcessor encodes with base64::STANDARD — decode with the same engine.
    // Own-field gate (#4802): extracting/storing/returning OCR text requires the
    // ocr_processing consent. A manual capture allows the image itself via the
    // screen_capture consent, but OCR text needs a separate consent, so it is
    // discarded as None when ocr_processing is not granted (ConsentPermissions).
    let (image_bytes, ocr_text) =
        manual_picture(frame.image_payload.as_ref(), permissions.ocr_processing);

    // Persist frame image if storage available — capture file path for metadata
    let check = || recheck_scene(&permit, ocr_text.as_deref(), None);
    check()?;
    let file_path: Option<String> =
        if let (Some(ref fs), Some(ref bytes)) = (&state.capture.frame_storage, &image_bytes) {
            fs.save_frame_authorized(frame.metadata.timestamp, bytes, &permit)
                .await
                .ok()
                .map(|p| p.to_string_lossy().to_string())
        } else {
            None
        };

    // Persist metadata to SQLite — synchronous method, use block_in_place.
    // Pass file_path so the metadata row links to the saved image file.
    let storage = state.storage.clone();
    let metadata_ref = frame.metadata.clone();
    let ocr_ref = ocr_text.clone();
    let fp_ref = file_path.clone();
    check()?;
    let frame_id = tokio::task::block_in_place(|| {
        storage
            .save_frame_metadata(&metadata_ref, fp_ref.as_deref(), ocr_ref.as_deref())
            .ok()
            .map(|row_id| row_id.to_string())
    });

    // Emit capture feedback flash to overlay
    check()?;
    let ts = frame.metadata.timestamp.to_rfc3339();
    if let Some(ref overlay) = state.magic_overlay {
        overlay.emit_capture_feedback(&ts);
    }

    Ok(ManualCaptureResponse {
        success: true,
        frame_id,
        timestamp: ts,
        resolution: Some(frame.metadata.resolution),
        ocr_text,
    })
}

// ── A2: Scene Analysis Command ───────────────────────────────────────

// Live OS accessibility tree IPC; policy gates are mutation-tested directly.
#[mutants::skip]
#[command]
pub async fn extract_ax_tree(
    state: tauri::State<'_, AppState>,
    app_name: Option<String>,
    max_depth: Option<u32>,
    max_elements: Option<usize>,
) -> Result<AccessibilityTreeSnapshotResponse, IpcError> {
    let max_depth = max_depth.unwrap_or(4).min(8);
    let max_elements = max_elements.unwrap_or(300).clamp(1, 1_000);

    let (active_app_name, active_window_title, active_app_bundle_id, active_window_bounds) =
        if let Some(ref monitor) = state.capture.activity_monitor {
            match monitor.collect_context().await {
                Ok(ctx) => match ctx.active_window {
                    Some(window) => (
                        window.app_name,
                        window.title,
                        window.app_bundle_id,
                        window.bounds,
                    ),
                    None => ("unknown".to_string(), String::new(), None, None),
                },
                Err(_) => ("unknown".to_string(), String::new(), None, None),
            }
        } else {
            ("unknown".to_string(), String::new(), None, None)
        };

    let matches_requested_app = requested_app_matches(
        app_name.as_deref(),
        &active_app_name,
        active_app_bundle_id.as_deref(),
    );

    let timestamp = chrono::Utc::now().to_rfc3339();
    let Some(ref extractor) = state.capture.accessibility_extractor else {
        return Ok(AccessibilityTreeSnapshotResponse {
            ok: false,
            requested_app_name: app_name,
            active_app_name,
            active_window_title,
            active_app_bundle_id,
            matches_requested_app,
            permission_granted: false,
            extractor_name: None,
            max_depth,
            max_elements,
            element_count: 0,
            elements: Vec::new(),
            error_code: Some("service.unavailable".to_string()),
            error_message: Some("Accessibility extractor not available".to_string()),
            timestamp,
        });
    };

    let extractor_name = Some(extractor.name().to_string());
    let permission_granted = extractor.has_permission();
    if !permission_granted {
        return Ok(AccessibilityTreeSnapshotResponse {
            ok: false,
            requested_app_name: app_name,
            active_app_name,
            active_window_title,
            active_app_bundle_id,
            matches_requested_app,
            permission_granted,
            extractor_name,
            max_depth,
            max_elements,
            element_count: 0,
            elements: Vec::new(),
            error_code: Some("permission.permission_denied".to_string()),
            error_message: Some(
                "Accessibility permission is not granted for AX tree extraction".to_string(),
            ),
            timestamp,
        });
    }

    // #6260: AX-tree extraction reads on-screen accessibility content (window /
    // menu / element titles + descriptions), so it must honor the SAME capture
    // privacy gate as its content-capture siblings (analyze_current_scene,
    // trigger_manual_capture): capture_enabled + screen_capture consent +
    // not-paused + schedule/active-hours/power gate. Without it, AX content
    // leaked even when the user had disabled capture, paused it, or withheld
    // screen_capture consent. Return the structured Ok-wrapped failure shape
    // (matching the extractor-unavailable / permission-denied branches) rather
    // than `?`-propagating.
    let config = state.live_config();
    let permissions = manual_capture_permissions(&state);
    if let Err(gate_err) = manual_capture_privacy_gate(
        &config,
        &permissions,
        state.capture_paused.load(Ordering::Relaxed),
        active_window_bounds.as_ref(),
        &active_app_name,
        &active_window_title,
    ) {
        return Ok(AccessibilityTreeSnapshotResponse {
            ok: false,
            requested_app_name: app_name,
            active_app_name,
            active_window_title,
            active_app_bundle_id,
            matches_requested_app,
            permission_granted,
            extractor_name,
            max_depth,
            max_elements,
            element_count: 0,
            elements: Vec::new(),
            error_code: Some("permission.permission_denied".to_string()),
            error_message: Some(gate_err.message().to_string()),
            timestamp,
        });
    }

    let pii_level = config.privacy.pii_filter_level;
    // Reuse the gate-fetched permissions: full_text_extraction is a SEPARATE
    // own-field consent that decides PII escalation inside the extractor (it does
    // not gate access — the composite gate above does).
    let has_consent = permissions.full_text_extraction;

    let extraction_result = if let Some(ref requested_app_name) = app_name {
        if requested_app_name.trim().is_empty() {
            extractor
                .extract_window_elements(max_depth, max_elements, pii_level, has_consent)
                .await
        } else {
            extractor
                .extract_application_elements(
                    requested_app_name,
                    max_depth,
                    max_elements,
                    pii_level,
                    has_consent,
                )
                .await
        }
    } else {
        extractor
            .extract_window_elements(max_depth, max_elements, pii_level, has_consent)
            .await
    };

    match extraction_result {
        Ok(elements) => {
            let elements: Vec<AccessibilityTreeElementDto> = elements
                .into_iter()
                .map(AccessibilityTreeElementDto::from)
                .collect();
            Ok(AccessibilityTreeSnapshotResponse {
                ok: true,
                requested_app_name: app_name,
                active_app_name,
                active_window_title,
                active_app_bundle_id,
                matches_requested_app,
                permission_granted,
                extractor_name,
                max_depth,
                max_elements,
                element_count: elements.len(),
                elements,
                error_code: None,
                error_message: None,
                timestamp,
            })
        }
        Err(error) => {
            let (error_code, error_message) = core_error_parts(error);
            Ok(AccessibilityTreeSnapshotResponse {
                ok: false,
                requested_app_name: app_name,
                active_app_name,
                active_window_title,
                active_app_bundle_id,
                matches_requested_app,
                permission_granted,
                extractor_name,
                max_depth,
                max_elements,
                element_count: 0,
                elements: Vec::new(),
                error_code: Some(error_code),
                error_message: Some(error_message),
                timestamp,
            })
        }
    }
}

// macOS-only OS AX focus observer IPC; policy gates are mutation-tested directly.
#[mutants::skip]
#[command]
pub async fn start_ax_focus_observer(
    state: tauri::State<'_, AppState>,
    app_name: Option<String>,
) -> Result<AxFocusObserverResponse, IpcError> {
    let timestamp = chrono::Utc::now().to_rfc3339();
    #[cfg(target_os = "macos")]
    {
        use maekon_core::ports::accessibility::AccessibilityExtractor;

        let extractor = maekon_vision::accessibility::MacOsNativeAccessibility::new();
        if !extractor.has_permission() {
            return Ok(AxFocusObserverResponse {
                ok: false,
                requested_app_name: app_name,
                observed_pid: None,
                running: false,
                focus_changed: false,
                error_code: Some("permission.permission_denied".to_string()),
                error_message: Some(
                    "Accessibility permission is not granted for AX focus observer".to_string(),
                ),
                timestamp,
            });
        }

        let config = state.live_config();
        let permissions = manual_capture_permissions(&state);
        if let Err(gate_err) = capture_policy_privacy_gate(
            &config,
            &permissions,
            state.capture_paused.load(Ordering::Relaxed),
            None,
        ) {
            stop_ax_focus_observer_if_running();
            return Ok(AxFocusObserverResponse {
                ok: false,
                requested_app_name: app_name,
                observed_pid: None,
                running: false,
                focus_changed: false,
                error_code: Some("permission.permission_denied".to_string()),
                error_message: Some(gate_err.message().to_string()),
                timestamp,
            });
        }

        let pid = std::process::id() as i32;
        let Some(handle) = maekon_vision::accessibility::FocusObserverHandle::start(pid) else {
            return Ok(AxFocusObserverResponse {
                ok: false,
                requested_app_name: app_name,
                observed_pid: Some(pid as u32),
                running: false,
                focus_changed: false,
                error_code: Some("accessibility.observer_unavailable".to_string()),
                error_message: Some("AX focus observer could not be started".to_string()),
                timestamp,
            });
        };

        let observed_pid = handle.observed_pid() as u32;
        let mut slot = ax_focus_observer_slot().lock();
        if let Some(mut old_handle) = slot.take() {
            old_handle.stop();
        }
        *slot = Some(handle);

        Ok(AxFocusObserverResponse {
            ok: true,
            requested_app_name: app_name,
            observed_pid: Some(observed_pid),
            running: true,
            focus_changed: false,
            error_code: None,
            error_message: None,
            timestamp,
        })
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = state;
        Ok(AxFocusObserverResponse {
            ok: false,
            requested_app_name: app_name,
            observed_pid: None,
            running: false,
            focus_changed: false,
            error_code: Some("platform.unsupported".to_string()),
            error_message: Some("AX focus observer debug IPC is macOS-only".to_string()),
            timestamp,
        })
    }
}

// macOS-only OS AX focus observer IPC; policy gates are mutation-tested directly.
#[mutants::skip]
#[command]
pub async fn poll_ax_focus_observer(
    state: tauri::State<'_, AppState>,
) -> Result<AxFocusObserverResponse, IpcError> {
    let timestamp = chrono::Utc::now().to_rfc3339();
    #[cfg(target_os = "macos")]
    {
        let config = state.live_config();
        let permissions = manual_capture_permissions(&state);
        if let Err(gate_err) = capture_policy_privacy_gate(
            &config,
            &permissions,
            state.capture_paused.load(Ordering::Relaxed),
            None,
        ) {
            stop_ax_focus_observer_if_running();
            return Ok(AxFocusObserverResponse {
                ok: false,
                requested_app_name: None,
                observed_pid: None,
                running: false,
                focus_changed: false,
                error_code: Some("permission.permission_denied".to_string()),
                error_message: Some(gate_err.message().to_string()),
                timestamp,
            });
        }
        let slot = ax_focus_observer_slot().lock();
        if let Some(handle) = slot.as_ref() {
            let observed_pid = handle.observed_pid() as u32;
            let focus_changed = handle.has_focus_changed();
            return Ok(AxFocusObserverResponse {
                ok: true,
                requested_app_name: None,
                observed_pid: Some(observed_pid),
                running: true,
                focus_changed,
                error_code: None,
                error_message: None,
                timestamp,
            });
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = state;
    }

    Ok(AxFocusObserverResponse {
        ok: false,
        requested_app_name: None,
        observed_pid: None,
        running: false,
        focus_changed: false,
        error_code: Some("accessibility.observer_not_running".to_string()),
        error_message: Some("AX focus observer is not running".to_string()),
        timestamp,
    })
}

#[command]
pub async fn stop_ax_focus_observer() -> Result<AxFocusObserverResponse, IpcError> {
    let timestamp = chrono::Utc::now().to_rfc3339();
    #[cfg(target_os = "macos")]
    {
        let mut slot = ax_focus_observer_slot().lock();
        if let Some(mut handle) = slot.take() {
            let observed_pid = handle.observed_pid() as u32;
            let focus_changed = handle.has_focus_changed();
            handle.stop();
            return Ok(AxFocusObserverResponse {
                ok: true,
                requested_app_name: None,
                observed_pid: Some(observed_pid),
                running: false,
                focus_changed,
                error_code: None,
                error_message: None,
                timestamp,
            });
        }
    }

    Ok(AxFocusObserverResponse {
        ok: false,
        requested_app_name: None,
        observed_pid: None,
        running: false,
        focus_changed: false,
        error_code: Some("accessibility.observer_not_running".to_string()),
        error_message: Some("AX focus observer is not running".to_string()),
        timestamp,
    })
}

#[command]
pub async fn analyze_current_scene(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
) -> Result<SceneAnalysisResponse, IpcError> {
    Ok(analyze_current_scene_snapshot(&app, &state).await?.response)
}

/// Side-effect-free scene-analysis use case shared by the diagnostic IPC and
/// explicit current-context suggestion orchestration. Queue mutation remains
/// outside this function, so `analyze_current_scene` itself stays read-only.
// Live OS screen/OCR/AX snapshot helper; policy gates and recheck are mutation-tested directly.
#[mutants::skip]
pub(crate) async fn analyze_current_scene_snapshot(
    app: &tauri::AppHandle,
    state: &AppState,
) -> Result<CurrentSceneSnapshot, IpcError> {
    // 1. Get current window context
    let monitor =
        state.capture.activity_monitor.as_ref().ok_or_else(|| {
            IpcError::new("service.unavailable", "Activity monitor not available")
        })?;

    let ctx = monitor.collect_context().await.map_err(IpcError::from)?;
    let observed_at = ctx.timestamp;
    let (app_name, window_title, window_bounds, app_bundle_id) = match ctx.active_window {
        Some(ref w) => (
            w.app_name.clone(),
            w.title.clone(),
            w.bounds,
            w.app_bundle_id.clone(),
        ),
        None => {
            return Ok(CurrentSceneSnapshot {
                response: SceneAnalysisResponse {
                    app_name: "unknown".to_string(),
                    window_title: String::new(),
                    timestamp: chrono::Utc::now().to_rfc3339(),
                    accessibility: None,
                    ocr_regions: Vec::new(),
                    gui_elements: Vec::new(),
                    work_type: None,
                },
                observed_at,
            });
        }
    };
    let config = state.live_config();
    let permissions = manual_capture_permissions(state);
    manual_capture_privacy_gate(
        &config,
        &permissions,
        state.capture_paused.load(Ordering::Relaxed),
        window_bounds.as_ref(),
        &app_name,
        &window_title,
    )?;

    // 2. Accessibility extraction (optional)
    let origin = state
        .capture
        .frame_processor
        .as_ref()
        .map(|fp| fp.begin_capture(ctx.active_window.as_ref()))
        .transpose()?;
    let window_title = recorded_title(&config, &permissions, &window_title);
    let accessibility = if let Some(ref extractor) = state.capture.accessibility_extractor {
        let pii_level = config.privacy.pii_filter_level;
        let has_consent =
            ConsentGate::from_ref(state.capture.consent_manager.as_ref()).may_extract_full_text();
        match extractor
            .extract_focused_element(pii_level, has_consent)
            .await
        {
            Ok(Some(elem)) => Some(AccessibilitySnapshot {
                focused_element: Some(FocusedElementDto {
                    role: elem.role.clone(),
                    label: elem.label.clone(),
                    extracted_text: elem.extracted_text.clone(),
                }),
                element_count: 1,
            }),
            Ok(None) => Some(AccessibilitySnapshot {
                focused_element: None,
                element_count: 0,
            }),
            Err(_) => None,
        }
    } else {
        None
    };

    // 3. Capture frame for OCR regions
    let ocr_regions = if let (Some(fp), Some(permit)) = (&state.capture.frame_processor, &origin) {
        let request = CaptureRequest {
            trigger_type: "scene_analysis".to_string(),
            importance: 0.8,
            app_name: app_name.clone(),
            window_title: window_title.clone(),
            monitor_id: None,
            app_bundle_id,
            window_bounds,
            // #8054 P2-1: HiDPI scale of the active window's monitor.
            screen_scale_factor: crate::capture_scale::active_monitor_scale_factor(
                Some(app),
                window_bounds.as_ref(),
            ),
            ocr_processing_permitted: permissions.ocr_processing,
        };
        match fp.capture_authorized(&request, permit).await {
            Ok(frame) => {
                let regions: Vec<OcrRegionDto> = frame
                    .ocr_regions
                    .into_iter()
                    .map(|r| OcrRegionDto {
                        text: r.text,
                        x: r.bbox.x,
                        y: r.bbox.y,
                        width: r.bbox.width,
                        height: r.bbox.height,
                        confidence: r.confidence,
                    })
                    .collect();
                // Own-field gate (#4802): if the ocr_processing consent is absent,
                // discard the OCR region text. Same as the sibling paths
                // trigger_manual_capture / handle_frame_capture. `permissions` was
                // already fetched above (~:696).
                gate_scene_ocr_regions(regions, permissions.ocr_processing)
            }
            Err(_) => Vec::new(),
        }
    } else {
        Vec::new()
    };

    // GUI elements from OCR regions via GuiElementDetector
    let gui_elements: Vec<GuiElementDto> = if !ocr_regions.is_empty() {
        let resolution = (1920_u32, 1080_u32);
        let pii_level = config.privacy.pii_filter_level;
        let detector = maekon_vision::gui_detector::GuiElementDetector::new(resolution, pii_level);

        ocr_regions
            .iter()
            .map(|r| {
                let bbox = maekon_core::models::frame::BoundingBox {
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                };
                let (element_type, type_confidence) =
                    detector.infer_element_type_scored(&r.text, &bbox);
                GuiElementDto {
                    role: format!("{element_type:?}"),
                    label: Some(r.text.clone()),
                    bounds: Some((r.x as i32, r.y as i32, r.width, r.height)),
                    type_confidence,
                }
            })
            .collect()
    } else {
        Vec::new()
    };

    // Work type classification
    let ocr_sample = ocr_regions.first().map(|r| r.text.as_str());
    let work_type = state.capture.work_classifier.as_ref().map(|clf| {
        let focused_role = accessibility
            .as_ref()
            .and_then(|a| a.focused_element.as_ref())
            .map(|f| f.role.as_str());
        format!(
            "{:?}",
            clf.classify(&app_name, &window_title, focused_role, ocr_sample)
        )
    });

    if let Some(permit) = &origin {
        recheck_scene(permit, ocr_sample, accessibility.as_ref())?;
    }
    Ok(CurrentSceneSnapshot {
        response: SceneAnalysisResponse {
            app_name,
            window_title,
            timestamp: chrono::Utc::now().to_rfc3339(),
            accessibility,
            ocr_regions,
            gui_elements,
            work_type,
        },
        observed_at,
    })
}

/// The permit must still cover every kind of content in the finished response.
fn recheck_scene(
    permit: &CapturePermit,
    ocr_text: Option<&str>,
    accessibility: Option<&AccessibilitySnapshot>,
) -> Result<(), CoreError> {
    permit.check(CaptureAccess::CurrentScene)?;
    if ocr_text.is_some() {
        permit.check(CaptureAccess::Ocr)?;
    }
    let focused = accessibility.and_then(|ax| ax.focused_element.as_ref());
    if focused.is_some_and(|element| element.extracted_text.is_some()) {
        permit.check(CaptureAccess::FullText)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "capture_tests.rs"]
mod tests;
