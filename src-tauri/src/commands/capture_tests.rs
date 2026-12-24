use super::*;
use maekon_core::config::AppConfig;
use maekon_core::consent::ConsentPermissions;
use maekon_core::models::context::WindowBounds;

fn allowed_permissions() -> ConsentPermissions {
    ConsentPermissions {
        screen_capture: true,
        ..ConsentPermissions::default()
    }
}

fn bounds() -> WindowBounds {
    WindowBounds {
        x: 10,
        y: 20,
        width: 640,
        height: 480,
    }
}

#[test]
fn manual_capture_gate_blocks_when_capture_disabled() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = false;

    let result = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        false,
        Some(&bounds()),
        "TextEdit",
        "Untitled",
    );

    assert_eq!(result, Err(ManualCaptureGateError::CaptureDisabled));
}

#[test]
fn manual_capture_gate_blocks_without_screen_capture_consent() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;

    let result = manual_capture_privacy_gate(
        &config,
        &ConsentPermissions::default(),
        false,
        Some(&bounds()),
        "TextEdit",
        "Untitled",
    );

    assert_eq!(
        result,
        Err(ManualCaptureGateError::ScreenCaptureConsentMissing)
    );
}

#[test]
fn manual_capture_gate_blocks_when_capture_is_paused() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;

    let result = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        true,
        Some(&bounds()),
        "TextEdit",
        "Untitled",
    );

    assert_eq!(result, Err(ManualCaptureGateError::CapturePaused));
}

#[test]
fn manual_capture_gate_requires_window_bounds() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;

    let result = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        false,
        None,
        "TextEdit",
        "Untitled",
    );

    assert_eq!(result, Err(ManualCaptureGateError::WindowBoundsRequired));
}

#[test]
fn manual_capture_gate_allows_when_scheduled_capture_gate_allows() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;

    let result = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        false,
        Some(&bounds()),
        "TextEdit",
        "Untitled",
    );

    assert_eq!(result, Ok(()));
}

/// #7909 (T1.1): the exclusion policy applies at capture time — a manual,
/// user-initiated capture of an app on the excluded list must be blocked.
#[test]
fn manual_capture_gate_blocks_excluded_app() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;
    config.privacy.excluded_apps = vec!["Slack".to_string()];

    let result = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        false,
        Some(&bounds()),
        "Slack",
        "General",
    );

    assert_eq!(result, Err(ManualCaptureGateError::ExcludedApp));
}

/// #8879: Windows reports the executable identity with `.exe`, while the
/// settings surface stores the human-facing application name.
#[test]
fn manual_capture_gate_blocks_excluded_windows_executable() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;
    config.privacy.excluded_apps = vec!["Notepad".to_string()];

    let result = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        false,
        Some(&bounds()),
        "Notepad.exe",
        "Untitled - Notepad",
    );

    assert_eq!(result, Err(ManualCaptureGateError::ExcludedApp));
}

/// #7909 (T1.1): `auto_exclude_sensitive` defaults on, so sensitive apps
/// (password managers, banking) are blocked from manual capture without
/// any explicit list entry.
#[test]
fn manual_capture_gate_auto_blocks_sensitive_app() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;

    let result = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        false,
        Some(&bounds()),
        "1Password",
        "Unlock",
    );

    assert_eq!(result, Err(ManualCaptureGateError::ExcludedApp));
}

/// Own-field gate (#4802): when only screen_capture is granted
/// (ocr_processing=false), the manual-capture OCR text must be discarded (None).
#[test]
fn manual_ocr_not_collected_with_only_screen_capture() {
    let perms = allowed_permissions();
    assert!(perms.screen_capture, "composite gate passes");
    assert!(!perms.ocr_processing, "ocr_processing defaults to false");
    let gated = gate_manual_ocr_text(Some("user@example.com".to_string()), perms.ocr_processing);
    assert!(
        gated.is_none(),
        "without ocr_processing, manual-capture OCR text is None (no leak)"
    );
}

/// Own-field gate (#4802): when ocr_processing is granted, the manual-capture OCR text must be preserved.
#[test]
fn manual_ocr_collected_when_own_field_granted() {
    let perms = ConsentPermissions {
        screen_capture: true,
        ocr_processing: true,
        ..ConsentPermissions::default()
    };
    let gated = gate_manual_ocr_text(Some("agenda 2026".to_string()), perms.ocr_processing);
    assert_eq!(
        gated.as_deref(),
        Some("agenda 2026"),
        "with ocr_processing granted, manual-capture OCR text is preserved"
    );
}

fn sample_ocr_regions() -> Vec<OcrRegionDto> {
    vec![OcrRegionDto {
        text: "user@example.com".to_string(),
        x: 1,
        y: 2,
        width: 100,
        height: 20,
        confidence: 0.9,
    }]
}

/// Own-field gate (#4802): when only screen_capture is granted
/// (ocr_processing=false), the OCR region text of analyze_current_scene must be
/// discarded (empty Vec).
#[test]
fn scene_ocr_not_collected_with_only_screen_capture() {
    let perms = allowed_permissions();
    assert!(perms.screen_capture, "composite gate passes");
    assert!(!perms.ocr_processing, "ocr_processing defaults to false");
    let gated = gate_scene_ocr_regions(sample_ocr_regions(), perms.ocr_processing);
    assert!(
        gated.is_empty(),
        "without ocr_processing, scene OCR regions are an empty Vec (no leak)"
    );
}

/// Own-field gate (#4802): when ocr_processing is granted, the OCR regions of analyze_current_scene are preserved.
#[test]
fn scene_ocr_collected_when_own_field_granted() {
    let perms = ConsentPermissions {
        screen_capture: true,
        ocr_processing: true,
        ..ConsentPermissions::default()
    };
    let gated = gate_scene_ocr_regions(sample_ocr_regions(), perms.ocr_processing);
    assert_eq!(
        gated.len(),
        1,
        "with ocr_processing granted, scene OCR regions are preserved"
    );
    assert_eq!(gated[0].text, "user@example.com");
}

/// Counts each access that a response recheck asks for, and can refuse one.
#[derive(Default)]
struct SceneGuard {
    asked: std::sync::Mutex<Vec<&'static str>>,
    refused: Option<&'static str>,
}

impl maekon_core::ports::vision::CaptureGuard for SceneGuard {
    fn check(&self, access: CaptureAccess) -> Result<(), CoreError> {
        let name = match access {
            CaptureAccess::CurrentScene => "scene",
            CaptureAccess::Ocr => "ocr",
            CaptureAccess::FullText => "full text",
            other => unreachable!("a finished response never asks for {other:?}"),
        };
        self.asked.lock().unwrap().push(name);
        if self.refused == Some(name) {
            return Err(maekon_core::ports::vision::capture_denied("refused"));
        }
        Ok(())
    }
}

#[test]
fn finished_scene_is_rechecked_for_exactly_the_content_it_carries() {
    let focused = |extracted_text: Option<&str>| AccessibilitySnapshot {
        focused_element: Some(FocusedElementDto {
            role: "AXTextField".to_string(),
            label: None,
            extracted_text: extracted_text.map(str::to_string),
        }),
        element_count: 1,
    };
    for (ocr_text, accessibility, expected) in [
        (None, None, vec!["scene"]),
        (None, Some(focused(None)), vec!["scene"]),
        (Some("price"), None, vec!["scene", "ocr"]),
        (
            None,
            Some(focused(Some("text"))),
            vec!["scene", "full text"],
        ),
        (
            Some("price"),
            Some(focused(Some("text"))),
            vec!["scene", "ocr", "full text"],
        ),
    ] {
        let guard = std::sync::Arc::new(SceneGuard::default());
        let permit = CapturePermit::new(guard.clone());
        recheck_scene(&permit, ocr_text, accessibility.as_ref()).unwrap();
        assert_eq!(*guard.asked.lock().unwrap(), expected);

        for refused in expected {
            let permit = CapturePermit::new(std::sync::Arc::new(SceneGuard {
                refused: Some(refused),
                ..Default::default()
            }));
            recheck_scene(&permit, ocr_text, accessibility.as_ref())
                .expect_err("content without its access must not leave the command");
        }
    }
}

#[test]
fn manual_capture_and_ax_observer_gates_block_privacy_mode_with_typed_ipc_error() {
    let mut config = AppConfig::default_config();
    config.vision.capture_enabled = true;
    config.vision.privacy_mode = true;

    let manual_err = manual_capture_privacy_gate(
        &config,
        &allowed_permissions(),
        false,
        Some(&bounds()),
        "TextEdit",
        "Untitled",
    )
    .expect_err("Privacy Mode must block manual capture");
    assert_eq!(manual_err, ManualCaptureGateError::PrivacyModeActive);
    let ipc_err = IpcError::from(manual_err);
    assert_eq!(ipc_err.code, "permission.permission_denied");
    assert!(
        ipc_err.message.contains("Privacy Mode"),
        "unexpected message: {}",
        ipc_err.message
    );

    // AX focus observer uses capture_policy_privacy_gate without window bounds.
    let ax_err = capture_policy_privacy_gate(&config, &allowed_permissions(), false, None)
        .expect_err("Privacy Mode must block AX focus observer");
    assert_eq!(ax_err, ManualCaptureGateError::PrivacyModeActive);

    // Positive control after Privacy Mode release.
    config.vision.privacy_mode = false;
    assert_eq!(
        capture_policy_privacy_gate(&config, &allowed_permissions(), false, None),
        Ok(())
    );
    assert_eq!(
        manual_capture_privacy_gate(
            &config,
            &allowed_permissions(),
            false,
            Some(&bounds()),
            "TextEdit",
            "Untitled",
        ),
        Ok(())
    );

    // Schedule/active-hours block still produces PrivacyGateBlocked when other terms pass.
    let mut outside_hours = config.clone();
    outside_hours.schedule.active_hours_enabled = true;
    outside_hours.schedule.active_start_hour = 9;
    outside_hours.schedule.active_end_hour = 9;
    assert_eq!(
        capture_policy_privacy_gate(&outside_hours, &allowed_permissions(), false, None),
        Err(ManualCaptureGateError::PrivacyGateBlocked)
    );
}

#[test]
fn live_config_privacy_mode_toggle_blocks_manual_gate_and_never_revives_prior_permit() {
    use maekon_core::ports::vision::{
        CaptureAuthority, CaptureObservationError, CaptureObserver, CaptureScene, CaptureWindow,
    };
    use maekon_vision::capture_authority::{CaptureEnvironment, LiveCaptureAuthority};

    struct StaticObserver;
    impl CaptureObserver for StaticObserver {
        fn check_permission(&self) -> Result<(), CaptureObservationError> {
            Ok(())
        }
        fn observe(
            &self,
            _display_id: Option<u32>,
        ) -> Result<CaptureScene, CaptureObservationError> {
            let fg = CaptureWindow {
                native_id: 1,
                pid: 42,
                app_name: "TextEdit".into(),
                title: "Notes".into(),
                bounds: bounds(),
            };
            Ok(CaptureScene {
                foreground: fg.clone(),
                display_id: 1,
                display_bounds: WindowBounds {
                    x: 0,
                    y: 0,
                    width: 1920,
                    height: 1080,
                },
                windows: vec![fg],
            })
        }
    }

    let fixture = crate::commands::capture_status::tests::PauseFixture::with_config_manager(true);
    let config_manager = fixture
        .state
        .config_manager
        .clone()
        .expect("fixture has live ConfigManager");
    let consent = fixture
        .state
        .capture
        .consent_manager
        .clone()
        .expect("fixture has ConsentManager");
    let authority = LiveCaptureAuthority::new(
        config_manager.clone(),
        consent,
        fixture.state.capture_pause_state.clone(),
        std::sync::Arc::new(StaticObserver),
        std::sync::Arc::new(|| CaptureEnvironment {
            now: chrono::Local::now(),
            battery_saver_active: false,
        }),
    );

    // Boot-time snapshot starts with privacy_mode = false; gate and permit are open.
    assert!(!fixture.state.config.vision.privacy_mode);
    let perms = manual_capture_permissions(&fixture.state);
    assert_eq!(
        manual_capture_privacy_gate(
            &fixture.state.live_config(),
            &perms,
            fixture.state.capture_paused.load(Ordering::Relaxed),
            Some(&bounds()),
            "TextEdit",
            "Notes",
        ),
        Ok(())
    );
    let prior_permit = authority
        .authorize(None)
        .expect("initial permit succeeds while Privacy Mode is off");
    assert_eq!(
        prior_permit
            .check(CaptureAccess::CurrentScene)
            .expect("prior permit succeeds while Privacy Mode is off"),
        ()
    );

    // Toggle Privacy Mode ON via live ConfigManager (boot-time state.config stays false).
    config_manager
        .update_with(|cfg| {
            cfg.vision.privacy_mode = true;
            Ok(())
        })
        .expect("enable privacy mode");
    assert!(!fixture.state.config.vision.privacy_mode);
    assert_eq!(
        manual_capture_privacy_gate(
            &fixture.state.live_config(),
            &perms,
            fixture.state.capture_paused.load(Ordering::Relaxed),
            Some(&bounds()),
            "TextEdit",
            "Notes",
        ),
        Err(ManualCaptureGateError::PrivacyModeActive)
    );
    let denied_while_on = prior_permit
        .check(CaptureAccess::CurrentScene)
        .expect_err("prior permit must fail while Privacy Mode is on");
    assert_eq!(
        denied_while_on.code(),
        maekon_core::error_codes::PermissionCode::PrivacyDenied.as_str()
    );

    // Toggle Privacy Mode back OFF (false -> true -> false):
    // prior_permit MUST stay revoked (non-revival via capture_policy_epoch), while a fresh permit works.
    config_manager
        .update_with(|cfg| {
            cfg.vision.privacy_mode = false;
            Ok(())
        })
        .expect("disable privacy mode");
    let still_revoked = prior_permit
        .check(CaptureAccess::CurrentScene)
        .expect_err("false->true->false toggle must never revive a pre-privacy-mode permit");
    assert_eq!(
        still_revoked.code(),
        maekon_core::error_codes::PermissionCode::PrivacyDenied.as_str()
    );
    let fresh_permit = authority
        .authorize(None)
        .expect("fresh permit succeeds after Privacy Mode release");
    assert_eq!(
        fresh_permit
            .check(CaptureAccess::CurrentScene)
            .expect("fresh permit succeeds after Privacy Mode release"),
        ()
    );
    assert_eq!(
        manual_capture_privacy_gate(
            &fixture.state.live_config(),
            &perms,
            fixture.state.capture_paused.load(Ordering::Relaxed),
            Some(&bounds()),
            "TextEdit",
            "Notes",
        ),
        Ok(())
    );
}

#[test]
fn manual_capture_keeps_whole_and_small_pictures() {
    let full = ImagePayload::Full {
        data: BASE64.encode(b"whole"),
        format: "webp".into(),
        ocr_text: Some("agenda 2026".into()),
    };
    assert_eq!(
        manual_picture(Some(&full), true),
        (Some(b"whole".to_vec()), Some("agenda 2026".into()))
    );
    assert_eq!(
        manual_picture(Some(&full), false),
        (Some(b"whole".to_vec()), None)
    );
    // #14609: nobody read the text of this screen.
    let small = ImagePayload::Thumbnail {
        data: BASE64.encode(b"small"),
        width: 80,
        height: 45,
    };
    assert_eq!(
        manual_picture(Some(&small), true),
        (Some(b"small".to_vec()), None)
    );
    assert_eq!(manual_picture(None, true), (None, None));
}
