//! Platform-native OCR provider using OS-level text recognition APIs.
//!
//! On macOS, this uses Vision.framework's `VNRecognizeTextRequest` via raw
//! objc2 FFI. On Windows, this uses WinRT `Windows.Media.Ocr.OcrEngine`.
//! On other platforms, `create_native_ocr()` returns `None`.

use maekon_core::ports::ocr_provider::OcrProvider;
use std::sync::Arc;

pub mod benchmark;

/// Platform-independent WebP decode helper used by `windows` (WIC has no
/// WebP codec). Unconditionally compiled — not gated by `target_os` — so
/// it stays unit-testable on every development host, mirroring the
/// `benchmark` module above.
pub mod webp_decode;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "windows")]
mod windows;

/// Keep the built-in Windows reader typed so context OCR can use the original
/// pixels. An injected provider always uses its normal encoded-image contract.
#[cfg(not(feature = "ocr"))]
#[derive(Clone)]
pub(crate) enum FrameOcr {
    #[cfg(target_os = "windows")]
    Windows(windows::WindowsNativeOcr),
    Provider(Arc<dyn OcrProvider>),
}

#[cfg(not(feature = "ocr"))]
impl FrameOcr {
    pub(crate) fn platform(languages: &[String]) -> Option<Self> {
        #[cfg(target_os = "windows")]
        {
            Some(Self::Windows(windows::WindowsNativeOcr::new(languages)))
        }
        #[cfg(not(target_os = "windows"))]
        {
            create_native_ocr_with_languages(languages).map(Self::Provider)
        }
    }

    pub(crate) fn as_provider(&self) -> &dyn OcrProvider {
        match self {
            #[cfg(target_os = "windows")]
            Self::Windows(ocr) => ocr,
            Self::Provider(provider) => provider.as_ref(),
        }
    }
}

/// Default OCR recognition languages (BCP-47) for platform-native providers.
///
/// ONESHIM targets Korean-speaking users, so Korean is prioritized ahead of
/// English. macOS Vision honors this list via `setRecognitionLanguages:`;
/// Windows Media.Ocr instead uses the OS user-profile language packs (#8054).
pub const DEFAULT_OCR_LANGUAGES: [&str; 2] = ["ko-KR", "en-US"];

/// Owned copy of [`DEFAULT_OCR_LANGUAGES`] for callers that thread a
/// `Vec<String>` (e.g. config-driven overrides) into the OCR pipeline.
#[must_use]
pub fn default_ocr_languages() -> Vec<String> {
    DEFAULT_OCR_LANGUAGES
        .iter()
        .map(|lang| (*lang).to_string())
        .collect()
}

/// Create platform-native OCR provider with the default recognition languages.
///
/// Returns `Some(Arc<dyn OcrProvider>)` on macOS (Vision.framework) and
/// Windows (WinRT Media.Ocr), `None` on all other platforms.
pub fn create_native_ocr() -> Option<Arc<dyn OcrProvider>> {
    create_native_ocr_with_languages(&default_ocr_languages())
}

/// Create a platform-native OCR provider that recognizes `languages` (BCP-47
/// identifiers, e.g. `ko-KR`, `en-US`).
///
/// macOS forwards the list to `VNRecognizeTextRequest.setRecognitionLanguages:`.
/// Windows Media.Ocr resolves languages from the OS user profile, so the list
/// is accepted for signature parity but not applied there. An empty list keeps
/// each platform's built-in default.
pub fn create_native_ocr_with_languages(languages: &[String]) -> Option<Arc<dyn OcrProvider>> {
    #[cfg(target_os = "macos")]
    {
        Some(Arc::new(macos::MacOsNativeOcr::new(languages.to_vec())))
    }

    #[cfg(target_os = "windows")]
    {
        Some(Arc::new(windows::WindowsNativeOcr::new(languages)))
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = languages;
        None
    }
}

/// Whether to read at Vision's accurate level, the only one with a Korean model,
/// on the macOS with this kernel release (`kern.osrelease`).
///
/// Not from macOS 27 on: there an accurate `VNRecognizeTextRequest` can stall
/// for half a minute and then fail, or find no text without an error. The
/// capture pipeline stores a screen without text unmasked, so these Macs keep
/// the fast level (#12196).
///
/// macOS 26 is Darwin 25 and macOS 27 is Darwin 27. The product version would
/// not do: macOS reports an older one to a binary built with an older SDK.
#[cfg(any(target_os = "macos", test))]
fn macos_reads_at_the_accurate_level(kernel_release: &str) -> bool {
    kernel_release
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major <= 25)
}

/// Whether a platform-native OCR engine CAN be constructed on the OS this
/// binary is compiled for.
///
/// `true` on macOS (Vision.framework) and Windows (WinRT Media.Ocr), `false`
/// on every other platform — including Linux, where `create_native_ocr()`
/// always returns `None` and shipped builds do not compile the leptess
/// (`feature = "ocr"`) fallback either (#7581/#7602).
///
/// Capability descriptors (UI feature flags, telemetry snapshots) should call
/// this instead of duck-typing `create_native_ocr().is_some()`, which would
/// construct — and immediately drop — a throwaway provider just to answer a
/// yes/no availability question. This is the honest, single source of truth
/// for "does this platform have ANY OCR engine wired into the shipped
/// (non-leptess) build" (#7602 audit ①: the absence must be explicit and
/// observable, never a silent hidden-empty).
#[must_use]
pub const fn native_ocr_platform_supported() -> bool {
    cfg!(any(target_os = "macos", target_os = "windows"))
}

#[cfg(test)]
mod macos_level_tests {
    use super::macos_reads_at_the_accurate_level;

    #[test]
    fn macos_up_to_26_reads_at_the_accurate_level() {
        for release in ["19.6.0", "24.6.0", "25.0.0", "25.4.0"] {
            assert!(macos_reads_at_the_accurate_level(release), "{release}");
        }
    }

    #[test]
    fn macos_27_and_unknown_releases_keep_the_fast_level() {
        for release in ["26.0.0", "27.0.0", "27.3.0", "28.0.0", "", "beta"] {
            assert!(!macos_reads_at_the_accurate_level(release), "{release}");
        }
    }
}

#[cfg(test)]
mod capability_tests {
    use super::{create_native_ocr, native_ocr_platform_supported};

    /// Cross-checks `native_ocr_platform_supported()` against
    /// `create_native_ocr()` directly (not merely against the same `cfg!`
    /// expression each is built from) so a future edit that updates one
    /// function's platform list without the other is caught here instead of
    /// silently drifting (#7602 audit ①).
    #[test]
    fn capability_flag_matches_create_native_ocr_availability() {
        assert_eq!(
            create_native_ocr().is_some(),
            native_ocr_platform_supported(),
            "native_ocr_platform_supported() must exactly track whether \
             create_native_ocr() can construct a provider on this platform"
        );
    }

    /// On this build target the flag must equal the documented macOS/Windows
    /// allow-list — including `false` on every other platform (Linux).
    #[test]
    fn capability_flag_matches_documented_platform_allow_list() {
        assert_eq!(
            native_ocr_platform_supported(),
            cfg!(any(target_os = "macos", target_os = "windows"))
        );
    }

    /// Inspection-only on this macOS host — Linux-gated code cannot compile
    /// here, so this test compiles and runs only on Linux CI. It proves by
    /// construction that on Linux `create_native_ocr()` returns `None` AND
    /// the capability descriptor honestly reports `false` for it, so no
    /// caller can silently keep assuming OCR is present (#7602 audit ①).
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn linux_reports_no_native_ocr_capability() {
        assert!(create_native_ocr().is_none());
        assert!(!native_ocr_platform_supported());
    }
}

#[cfg(test)]
mod benchmark_tests {
    use maekon_core::config::PiiFilterLevel;
    use maekon_core::error::CoreError;
    use maekon_core::ports::ocr_provider::OcrResult;

    use super::benchmark::{
        classify_windows_native_ocr_failure, summarize_windows_native_ocr_sample,
        WindowsNativeOcrFailureClass, WindowsNativeOcrSampleInput,
    };

    #[test]
    fn benchmark_summary_masks_text_and_normalizes_scaled_bounds() {
        let results = vec![OcrResult {
            text: "Settings user@example.com".to_string(),
            x: 100,
            y: 60,
            width: 300,
            height: 40,
            confidence: 1.0,
        }];

        let summary = summarize_windows_native_ocr_sample(
            WindowsNativeOcrSampleInput {
                sample_label: "maekon-settings-crop",
                image_width: 1200,
                image_height: 400,
                image_format: "png",
                display_scale: 2.0,
                latency_ms: 42,
            },
            Ok(&results),
            PiiFilterLevel::Strict,
        );

        assert!(summary.ok);
        assert_eq!(summary.extraction_count, 1);
        assert_eq!(summary.image_width, 1200);
        assert_eq!(summary.image_height, 400);
        assert_eq!(summary.display_scale, 2.0);
        assert_eq!(summary.logical_bounds_samples[0].x, 50);
        assert_eq!(summary.logical_bounds_samples[0].width, 150);
        assert!(summary.sanitized_text_samples[0].contains("[EMAIL]"));

        let serialized = serde_json::to_string(&summary).unwrap();
        assert!(!serialized.contains("user@example.com"));
        assert!(!serialized.contains("Settings user"));
    }

    #[test]
    fn benchmark_failure_class_distinguishes_windows_capability() {
        let error = CoreError::OcrError {
            code: maekon_core::error_codes::ProviderCode::OcrFailed,
            message: "OcrEngine creation failed: language pack unavailable".to_string(),
        };

        assert_eq!(
            classify_windows_native_ocr_failure(&error),
            WindowsNativeOcrFailureClass::WindowsOcrCapabilityMissing
        );
    }

    #[test]
    fn benchmark_failure_summary_masks_user_paths() {
        let error = CoreError::OcrError {
            code: maekon_core::error_codes::ProviderCode::OcrFailed,
            message: r"image read failed at C:\Users\Alice\AppData\Local\Temp\crop.png".to_string(),
        };

        let summary = summarize_windows_native_ocr_sample(
            WindowsNativeOcrSampleInput {
                sample_label: "external-reference-app-crop",
                image_width: 1200,
                image_height: 360,
                image_format: "png",
                display_scale: 1.5,
                latency_ms: 0,
            },
            Err(&error),
            PiiFilterLevel::Strict,
        );
        let serialized = serde_json::to_string(&summary).unwrap();

        assert!(serialized.contains(r"C:\\Users\\[USER]"));
        assert!(!serialized.contains("Alice"));
    }
}
