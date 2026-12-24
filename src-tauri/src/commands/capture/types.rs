use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct SceneAnalysisResponse {
    pub app_name: String,
    pub window_title: String,
    pub timestamp: String,
    pub accessibility: Option<AccessibilitySnapshot>,
    pub ocr_regions: Vec<OcrRegionDto>,
    pub gui_elements: Vec<GuiElementDto>,
    pub work_type: Option<String>,
}

pub(crate) struct CurrentSceneSnapshot {
    pub(crate) response: SceneAnalysisResponse,
    pub(crate) observed_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccessibilitySnapshot {
    pub focused_element: Option<FocusedElementDto>,
    pub element_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct GuiElementDto {
    pub role: String,
    pub label: Option<String>,
    pub bounds: Option<(i32, i32, u32, u32)>,
    /// Classification confidence for the inferred element type (0.0-1.0).
    pub type_confidence: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct FocusedElementDto {
    pub role: String,
    pub label: Option<String>,
    pub extracted_text: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OcrRegionDto {
    pub text: String,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub confidence: f32,
}

#[derive(Serialize)]
pub struct ManualCaptureResponse {
    pub success: bool,
    pub frame_id: Option<String>,
    pub timestamp: String,
    pub resolution: Option<(u32, u32)>,
    pub ocr_text: Option<String>,
}

#[derive(Serialize)]
pub struct AccessibilityTreeSnapshotResponse {
    pub ok: bool,
    pub requested_app_name: Option<String>,
    pub active_app_name: String,
    pub active_window_title: String,
    pub active_app_bundle_id: Option<String>,
    pub matches_requested_app: bool,
    pub permission_granted: bool,
    pub extractor_name: Option<String>,
    pub max_depth: u32,
    pub max_elements: usize,
    pub element_count: usize,
    pub elements: Vec<AccessibilityTreeElementDto>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub timestamp: String,
}

#[derive(Serialize)]
pub struct AxFocusObserverResponse {
    pub ok: bool,
    pub requested_app_name: Option<String>,
    pub observed_pid: Option<u32>,
    pub running: bool,
    pub focus_changed: bool,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub timestamp: String,
}

#[derive(Serialize)]
pub struct AccessibilityTreeElementDto {
    pub role: String,
    pub label: Option<String>,
    pub bounds: Option<ElementRectDto>,
}

#[derive(Serialize)]
pub struct ElementRectDto {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
