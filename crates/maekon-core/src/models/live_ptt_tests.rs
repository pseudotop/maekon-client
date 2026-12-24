use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use super::*;
use crate::error::CoreError;
use crate::error_codes::AudioCode;
use crate::models::audio::AudioBuffer;
use crate::ports::audio_capture::AudioCapturePort;

fn open_gate() -> LivePttGate {
    LivePttGate {
        session_active: true,
        voice_consented: true,
        window_focused: true,
        capture_paused: false,
        system_awake: true,
        device_connected: true,
        local_model_ready: true,
    }
}

struct DefaultCancelProbe {
    fail_stop: bool,
    stopped: AtomicBool,
}

impl AudioCapturePort for DefaultCancelProbe {
    fn start(&self) -> Result<(), CoreError> {
        Ok(())
    }

    fn stop(&self) -> Result<AudioBuffer, CoreError> {
        self.stopped.store(true, Ordering::SeqCst);
        if self.fail_stop {
            return Err(CoreError::AudioCapture {
                code: AudioCode::CaptureFailed,
                message: "stop failed".into(),
            });
        }
        Ok(AudioBuffer::new(vec![0.25, -0.25]))
    }

    fn is_capturing(&self) -> bool {
        false
    }
}

#[test]
fn default_audio_capture_port_cancel_capture_delegates_to_stop_and_propagates_errors() {
    let ok_probe = DefaultCancelProbe {
        fail_stop: false,
        stopped: AtomicBool::new(false),
    };
    ok_probe
        .cancel_capture()
        .expect("cancel_capture must succeed");
    assert!(ok_probe.stopped.load(Ordering::SeqCst));

    let err_probe = DefaultCancelProbe {
        fail_stop: true,
        stopped: AtomicBool::new(false),
    };
    let err = err_probe
        .cancel_capture()
        .expect_err("stop failure must propagate");
    assert!(err_probe.stopped.load(Ordering::SeqCst));
    assert!(matches!(
        err,
        CoreError::AudioCapture {
            code: AudioCode::CaptureFailed,
            ..
        }
    ));
}

#[test]
fn strictly_local_stt_provider_rejects_cloud_fallback_and_unknown_names() {
    assert!(is_strictly_local_stt_provider("whisper-local"));
    assert!(is_strictly_local_stt_provider("  WHISPER  "));
    assert!(is_strictly_local_stt_provider("local-ko-asr"));
    assert!(!is_strictly_local_stt_provider(""));
    assert!(!is_strictly_local_stt_provider("   "));
    assert!(!is_strictly_local_stt_provider("unknown-engine"));
    assert!(!is_strictly_local_stt_provider("openai-whisper-cloud"));
    assert!(!is_strictly_local_stt_provider("cloud-local"));
    assert!(!is_strictly_local_stt_provider("fallback"));
    assert!(!is_strictly_local_stt_provider("whisper-fallback"));
    assert!(!is_strictly_local_stt_provider("local-fallback"));
}

#[test]
fn gate_verifies_every_prerequisite_before_open_and_during_continuation() {
    assert_eq!(open_gate().verify_before_open(), Ok(()));
    assert_eq!(open_gate().verify_continue(), Ok(()));

    let mut g = open_gate();
    g.session_active = false;
    assert_eq!(
        g.verify_before_open(),
        Err(LivePttUnavailableReason::SessionInactive)
    );
    assert_eq!(g.verify_continue(), Err(LivePttAbortReason::SessionEnded));

    let mut g = open_gate();
    g.voice_consented = false;
    assert_eq!(
        g.verify_before_open(),
        Err(LivePttUnavailableReason::ConsentRequired)
    );
    assert_eq!(
        g.verify_continue(),
        Err(LivePttAbortReason::PermissionRevoked)
    );

    let mut g = open_gate();
    g.capture_paused = true;
    assert_eq!(
        g.verify_before_open(),
        Err(LivePttUnavailableReason::CapturePaused)
    );
    assert_eq!(g.verify_continue(), Err(LivePttAbortReason::CapturePaused));

    let mut g = open_gate();
    g.system_awake = false;
    assert_eq!(
        g.verify_before_open(),
        Err(LivePttUnavailableReason::SystemSleeping)
    );
    assert_eq!(g.verify_continue(), Err(LivePttAbortReason::SystemSleep));

    let mut g = open_gate();
    g.window_focused = false;
    assert_eq!(
        g.verify_before_open(),
        Err(LivePttUnavailableReason::WindowUnfocused)
    );
    assert_eq!(g.verify_continue(), Err(LivePttAbortReason::FocusLost));

    let mut g = open_gate();
    g.device_connected = false;
    assert_eq!(
        g.verify_before_open(),
        Err(LivePttUnavailableReason::DeviceUnavailable)
    );
    assert_eq!(
        g.verify_continue(),
        Err(LivePttAbortReason::DeviceDisconnected)
    );

    let mut g = open_gate();
    g.local_model_ready = false;
    assert_eq!(
        g.verify_before_open(),
        Err(LivePttUnavailableReason::ModelNotInstalled)
    );
    assert_eq!(
        g.verify_continue(),
        Err(LivePttAbortReason::ModelUnavailable)
    );
}

#[test]
fn turn_tracker_enforces_session_binding_key_repeat_and_busy_guards() {
    let mut tracker = LivePttTurnTracker::new();
    assert_eq!(tracker.session_generation(), 0);
    assert_eq!(tracker.active_turn(), None);
    assert!(!tracker.is_capturing());
    assert!(!tracker.is_transcribing());

    // Without an active session generation, press is rejected with SessionInactive.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::SessionInactive
        }
    );

    tracker.bind_session(7);
    assert_eq!(tracker.session_generation(), 7);

    // An orphan key-repeat before an initial keydown never opens a stream.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::KeyboardHold { repeat: true }),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::Busy
        }
    );
    assert_eq!(tracker.active_turn(), None);

    // Gate denial never allocates a turn number.
    let mut unconsented = open_gate();
    unconsented.voice_consented = false;
    assert_eq!(
        tracker.decide_press(unconsented, LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::ConsentRequired
        }
    );

    // First valid keyboard hold allocates turn 1.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::KeyboardHold { repeat: false }),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 7,
            turn_number: 1,
        }
    );
    assert_eq!(tracker.active_turn(), Some(1));
    assert!(tracker.is_capturing());
    assert!(!tracker.is_transcribing());

    // Key repeat during an active keyboard hold is ignored idempotently.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::KeyboardHold { repeat: true }),
        LivePttPressDecision::IgnoreKeyRepeat {
            session_generation: 7,
            turn_number: 1,
        }
    );

    // A competing pointer press or fresh keydown during capture is rejected with Busy.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::Busy
        }
    );
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::KeyboardHold { repeat: false }),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::Busy
        }
    );

    // Re-binding the exact same session generation preserves active state and turn counter.
    tracker.bind_session(7);
    assert_eq!(tracker.active_turn(), Some(1));

    // Completing turn 1 and starting turn 2 via pointer rejects keyboard repeat as Busy.
    assert_eq!(
        tracker.finish_capture_for_transcription(7, 1, MAX_LIVE_PTT_UTTERANCE, open_gate()),
        Ok(())
    );
    assert!(!tracker.is_capturing());
    assert!(tracker.is_transcribing());
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::KeyboardHold { repeat: true }),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::Busy
        }
    );

    let done = tracker.complete_turn(7, 1, Ok("  이번  달   단가 \n 보여 줘 "), open_gate());
    assert_eq!(
        done,
        Some(LivePttHandoff {
            session_generation: 7,
            turn_number: 1,
            outcome: LivePttFinalOutcome::Transcript {
                text: "이번 달 단가 보여 줘".into(),
            },
        })
    );
    // Duplicate completion for turn 1 is suppressed.
    assert_eq!(
        tracker.complete_turn(7, 1, Ok("이번 달 단가 보여 줘"), open_gate()),
        None
    );

    // Pointer press allocates turn 2; key repeat during pointer hold is rejected with Busy.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 7,
            turn_number: 2,
        }
    );
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::KeyboardHold { repeat: true }),
        LivePttPressDecision::Reject {
            reason: LivePttUnavailableReason::Busy
        }
    );

    // Advancing to session generation 8 resets turn counter and drops turn 2.
    tracker.bind_session(8);
    assert_eq!(tracker.session_generation(), 8);
    assert_eq!(tracker.active_turn(), None);
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 8,
            turn_number: 1,
        }
    );

    tracker.clear_session();
    assert_eq!(tracker.session_generation(), 0);
    assert_eq!(tracker.active_turn(), None);
}

#[test]
fn turn_tracker_enforces_15s_ceiling_open_failure_partial_preview_and_late_result_suppression() {
    let mut tracker = LivePttTurnTracker::new();
    tracker.bind_session(3);

    // Open failure rolls back only matching session & turn.
    assert_eq!(tracker.fail_open(3, 1), None);
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 3,
            turn_number: 1,
        }
    );
    assert_eq!(tracker.fail_open(99, 1), None);
    assert_eq!(tracker.fail_open(3, 99), None);
    assert_eq!(
        tracker.fail_open(3, 1),
        Some(LivePttHandoff {
            session_generation: 3,
            turn_number: 1,
            outcome: LivePttFinalOutcome::DeviceError,
        })
    );
    assert_eq!(tracker.active_turn(), None);

    // Turn 2: > 15s elapsed at release aborts with MaxDurationReached (15s exact is allowed).
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 3,
            turn_number: 2,
        }
    );
    assert_eq!(
        tracker.finish_capture_for_transcription(
            3,
            2,
            MAX_LIVE_PTT_UTTERANCE + Duration::from_millis(1),
            open_gate(),
        ),
        Err(LivePttHandoff {
            session_generation: 3,
            turn_number: 2,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::MaxDurationReached,
            },
        })
    );
    assert_eq!(tracker.active_turn(), None);

    // Turn 3: mismatched session/turn or non-capturing phase fails finish_capture_for_transcription.
    assert_eq!(
        tracker.finish_capture_for_transcription(3, 3, Duration::from_secs(1), open_gate()),
        Err(LivePttHandoff {
            session_generation: 3,
            turn_number: 3,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded,
            },
        })
    );
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 3,
            turn_number: 3,
        }
    );
    assert_eq!(
        tracker.finish_capture_for_transcription(99, 3, Duration::from_secs(1), open_gate()),
        Err(LivePttHandoff {
            session_generation: 99,
            turn_number: 3,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded,
            },
        })
    );
    assert_eq!(
        tracker.finish_capture_for_transcription(3, 99, Duration::from_secs(1), open_gate()),
        Err(LivePttHandoff {
            session_generation: 3,
            turn_number: 99,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded,
            },
        })
    );

    // Partial previews require matching session, active turn, open gate, and non-empty text.
    assert_eq!(tracker.accept_partial(99, 3, "단가", open_gate()), None);
    assert_eq!(tracker.accept_partial(3, 99, "단가", open_gate()), None);
    assert_eq!(tracker.accept_partial(3, 3, "   ", open_gate()), None);
    let mut unfocused = open_gate();
    unfocused.window_focused = false;
    assert_eq!(tracker.accept_partial(3, 3, "단가", unfocused), None);
    assert_eq!(
        tracker.accept_partial(3, 3, "  이번 달 단가 ", open_gate()),
        Some(LivePttPartialPreview {
            session_generation: 3,
            turn_number: 3,
            preview_text: "이번 달 단가".into(),
        })
    );

    // complete_turn is rejected while still in Capturing phase.
    assert_eq!(tracker.complete_turn(3, 3, Ok("단가"), open_gate()), None);

    // Transition turn 3 to Transcribing; repeating finish_capture_for_transcription fails cleanly.
    assert_eq!(
        tracker.finish_capture_for_transcription(3, 3, Duration::from_secs(2), open_gate()),
        Ok(())
    );
    assert_eq!(
        tracker.finish_capture_for_transcription(3, 3, Duration::from_secs(2), open_gate()),
        Err(LivePttHandoff {
            session_generation: 3,
            turn_number: 3,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded,
            },
        })
    );

    // Wrong session or wrong turn on complete_turn is ignored without consuming active turn 3.
    assert_eq!(tracker.complete_turn(99, 3, Ok("단가"), open_gate()), None);
    assert_eq!(tracker.complete_turn(3, 99, Ok("단가"), open_gate()), None);

    // Whitespace-only recognition becomes Silence.
    assert_eq!(
        tracker.complete_turn(3, 3, Ok("  \t\n "), open_gate()),
        Some(LivePttHandoff {
            session_generation: 3,
            turn_number: 3,
            outcome: LivePttFinalOutcome::Silence,
        })
    );
}

#[test]
fn turn_tracker_handles_mid_utterance_revocation_abort_and_recognition_errors() {
    let mut tracker = LivePttTurnTracker::new();
    assert_eq!(tracker.abort_active(LivePttAbortReason::Escape), None);
    tracker.bind_session(5);

    // Revocation detected at release cancels without entering Transcribing.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 5,
            turn_number: 1,
        }
    );
    let mut revoked = open_gate();
    revoked.voice_consented = false;
    assert_eq!(
        tracker.finish_capture_for_transcription(5, 1, Duration::from_secs(1), revoked),
        Err(LivePttHandoff {
            session_generation: 5,
            turn_number: 1,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::PermissionRevoked,
            },
        })
    );
    assert!(!tracker.is_transcribing());

    // Revocation arriving right before complete_turn suppresses transcript publication.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 5,
            turn_number: 2,
        }
    );
    assert_eq!(
        tracker.finish_capture_for_transcription(5, 2, Duration::from_secs(1), open_gate()),
        Ok(())
    );
    assert_eq!(
        tracker.complete_turn(5, 2, Ok("이번 달 단가"), revoked),
        Some(LivePttHandoff {
            session_generation: 5,
            turn_number: 2,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::PermissionRevoked,
            },
        })
    );

    // Recognition error is preserved explicitly.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 5,
            turn_number: 3,
        }
    );
    assert_eq!(
        tracker.finish_capture_for_transcription(5, 3, Duration::from_secs(1), open_gate()),
        Ok(())
    );
    assert_eq!(
        tracker.complete_turn(
            5,
            3,
            Err(LivePttFinalOutcome::RecognitionError),
            open_gate(),
        ),
        Some(LivePttHandoff {
            session_generation: 5,
            turn_number: 3,
            outcome: LivePttFinalOutcome::RecognitionError,
        })
    );

    // abort_active(DeviceDisconnected) keeps session generation; SessionEnded clears it to 0.
    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 5,
            turn_number: 4,
        }
    );
    assert_eq!(
        tracker.abort_active(LivePttAbortReason::DeviceDisconnected),
        Some(LivePttHandoff {
            session_generation: 5,
            turn_number: 4,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::DeviceDisconnected,
            },
        })
    );
    assert_eq!(tracker.session_generation(), 5);

    assert_eq!(
        tracker.decide_press(open_gate(), LivePttTrigger::PointerButton),
        LivePttPressDecision::OpenMicrophone {
            session_generation: 5,
            turn_number: 5,
        }
    );
    assert_eq!(
        tracker.abort_active(LivePttAbortReason::SessionEnded),
        Some(LivePttHandoff {
            session_generation: 5,
            turn_number: 5,
            outcome: LivePttFinalOutcome::Cancelled {
                reason: LivePttAbortReason::SessionEnded,
            },
        })
    );
    assert_eq!(tracker.session_generation(), 0);
}

#[test]
fn latency_distribution_computes_exact_nearest_rank_p50_p95_and_failure_denominator() {
    let empty = LivePttLatencyDistribution::from_samples(&[], 3);
    assert_eq!(
        empty,
        LivePttLatencyDistribution {
            total_attempts: 3,
            completed_samples: 0,
            failed_attempts: 3,
            p50_us: None,
            p95_us: None,
        }
    );

    // 3 unsorted samples + 2 failures -> total 5 (catches + vs - and + vs *).
    let small = LivePttLatencyDistribution::from_samples(&[900, 100, 200], 2);
    assert_eq!(
        small,
        LivePttLatencyDistribution {
            total_attempts: 5,
            completed_samples: 3,
            failed_attempts: 2,
            p50_us: Some(200),
            p95_us: Some(900),
        }
    );

    // 20 samples [100, 200, ..., 2000]: p50 = index 9 (1000), p95 = index 18 (1900).
    let twenty: Vec<u64> = (1..=20).map(|i| i * 100).rev().collect();
    let dist = LivePttLatencyDistribution::from_samples(&twenty, 1);
    assert_eq!(dist.total_attempts, 21);
    assert_eq!(dist.completed_samples, 20);
    assert_eq!(dist.failed_attempts, 1);
    assert_eq!(dist.p50_us, Some(1000));
    assert_eq!(dist.p95_us, Some(1900));
}
