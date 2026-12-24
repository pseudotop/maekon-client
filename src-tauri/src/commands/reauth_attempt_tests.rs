//! Re-authentication attempts through the wrong-PIN limit (#14323). Kept
//! apart from `reauth.rs` so that file stays under the ADR-013 size cap.

use super::*;
use crate::reauth::pin_attempts::FREE_ATTEMPTS as FREE;

fn storage() -> SqliteStorage {
    SqliteStorage::open_in_memory(30).expect("in-memory storage")
}

fn enroll(storage: &SqliteStorage, pin: &str) {
    let phc = hash_pin(pin).expect("hash");
    storage
        .set_meta_checked(REAUTH_PIN_HASH_KEY, &phc)
        .expect("store PIN");
}

/// A biometric verifier that answers with `outcome` and records the
/// reasons it was shown.
struct FakeVerifier {
    outcome: ReauthOutcome,
    reasons: parking_lot::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl ReauthVerifierPort for FakeVerifier {
    fn capabilities(&self) -> ReauthCapabilities {
        ReauthCapabilities {
            biometric_available: true,
            biometric_kind: Some("Touch ID".to_string()),
        }
    }

    async fn verify_biometric(&self, reason: &str) -> ReauthOutcome {
        self.reasons.lock().push(reason.to_string());
        self.outcome.clone()
    }
}

struct Attempt {
    gate: Arc<CaptureReauthGate>,
    verifier: Arc<FakeVerifier>,
    pin_attempts: Arc<PinAttemptLimiter>,
    storage: Arc<SqliteStorage>,
}

impl Attempt {
    fn new(biometric: ReauthOutcome) -> Self {
        let storage = storage();
        enroll(&storage, "2468");
        Self {
            gate: Arc::new(CaptureReauthGate::new(true, Duration::from_secs(300))),
            verifier: Arc::new(FakeVerifier {
                outcome: biometric,
                reasons: parking_lot::Mutex::new(Vec::new()),
            }),
            pin_attempts: Arc::new(PinAttemptLimiter::default()),
            storage: Arc::new(storage),
        }
    }

    async fn run(
        &self,
        method: ReauthMethod,
        pin: Option<&str>,
        reason: Option<&str>,
    ) -> Result<ReauthOutcome, IpcError> {
        authenticate(
            self.gate.clone(),
            self.verifier.clone(),
            self.pin_attempts.clone(),
            self.storage.clone(),
            AuthenticateRequest {
                method,
                pin: pin.map(str::to_string),
                reason: reason.map(str::to_string),
            },
        )
        .await
    }

    async fn pin(&self, pin: &str) -> ReauthOutcome {
        self.run(ReauthMethod::Pin, Some(pin), None)
            .await
            .expect("PIN attempt")
    }

    async fn wrong_pins(&self, count: u32) {
        for _ in 0..count {
            assert!(matches!(self.pin("0000").await, ReauthOutcome::Failed(_)));
        }
    }
}

#[tokio::test]
async fn a_correct_pin_opens_the_gate() {
    let attempt = Attempt::new(ReauthOutcome::Unsupported);
    assert_eq!(attempt.pin("2468").await, ReauthOutcome::Authenticated);
    assert!(attempt.gate.is_satisfied());
}

#[tokio::test]
async fn too_many_wrong_pins_lock_out_even_the_right_pin() {
    let attempt = Attempt::new(ReauthOutcome::Unsupported);
    attempt.wrong_pins(FREE).await;
    assert_eq!(attempt.pin("0000").await, ReauthOutcome::LockedOut(30));
    // How much of the wait is left depends on how busy the machine is.
    let right_pin = attempt.pin("2468").await;
    assert!(
        matches!(right_pin, ReauthOutcome::LockedOut(1..=30)),
        "{right_pin:?}"
    );
    assert!(!attempt.gate.is_satisfied());
}

#[tokio::test]
async fn a_biometric_success_opens_the_gate_and_clears_the_wrong_pin_count() {
    let attempt = Attempt::new(ReauthOutcome::Authenticated);
    attempt.wrong_pins(FREE).await;
    let outcome = attempt.run(ReauthMethod::Biometric, None, None).await;
    assert_eq!(outcome.expect("biometric"), ReauthOutcome::Authenticated);
    assert!(attempt.gate.is_satisfied());
    // The count starts over: the next wrong PIN is not the one that locks.
    attempt.wrong_pins(FREE).await;
}

#[tokio::test]
async fn a_failed_biometric_keeps_the_gate_locked_and_the_count() {
    let attempt = Attempt::new(ReauthOutcome::Failed("no match".to_string()));
    attempt.wrong_pins(FREE).await;
    let outcome = attempt.run(ReauthMethod::Biometric, None, None).await;
    assert_eq!(
        outcome.expect("biometric"),
        ReauthOutcome::Failed("no match".to_string())
    );
    assert!(!attempt.gate.is_satisfied());
    assert_eq!(attempt.pin("0000").await, ReauthOutcome::LockedOut(30));
}

#[tokio::test]
async fn the_biometric_prompt_gets_the_trimmed_reason_or_the_default() {
    let attempt = Attempt::new(ReauthOutcome::Cancelled);
    for reason in [Some("  Unlock settings  "), Some("   "), None] {
        let outcome = attempt.run(ReauthMethod::Biometric, None, reason).await;
        assert_eq!(outcome.expect("biometric"), ReauthOutcome::Cancelled);
    }
    assert_eq!(
        *attempt.verifier.reasons.lock(),
        [
            "Unlock settings".to_string(),
            DEFAULT_REAUTH_REASON.to_string(),
            DEFAULT_REAUTH_REASON.to_string(),
        ]
    );
    assert!(!attempt.gate.is_satisfied());
}

#[tokio::test]
async fn a_pin_request_without_a_pin_is_invalid() {
    let attempt = Attempt::new(ReauthOutcome::Unsupported);
    let err = attempt
        .run(ReauthMethod::Pin, None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, "validation.invalid_arguments");
    assert!(!attempt.gate.is_satisfied());
}

#[tokio::test]
async fn replacing_or_removing_the_pin_clears_the_wrong_pin_count() {
    let attempt = Attempt::new(ReauthOutcome::Unsupported);
    attempt.wrong_pins(FREE).await;
    attempt.gate.record_success();
    store_pin(
        &attempt.storage,
        &attempt.gate,
        &attempt.pin_attempts,
        false,
        "1357",
    )
    .expect("replace after re-auth");
    attempt.wrong_pins(FREE).await;
    assert_eq!(attempt.pin("1357").await, ReauthOutcome::Authenticated);

    attempt.wrong_pins(FREE).await;
    remove_pin(
        &attempt.storage,
        &attempt.gate,
        &attempt.pin_attempts,
        false,
    )
    .expect("remove after re-auth");
    enroll(&attempt.storage, "2468");
    attempt.wrong_pins(FREE).await;
}
