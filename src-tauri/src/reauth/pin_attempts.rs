//! Consecutive wrong-PIN limit for capture-history re-authentication.
//!
//! Without a limit, anyone at the unlocked device could guess the PIN
//! fallback at the speed of Argon2 verification — a 4-digit PIN in minutes.
//! After [`FREE_ATTEMPTS`] wrong PINs in a row, each further wrong PIN starts
//! a wait from [`LOCKOUT_STEPS`]; during a wait, PIN attempts are refused
//! without being checked. Any successful re-authentication (PIN or OS
//! biometrics) and any PIN change clears the count.
//!
//! The count and the end of the current wait are kept in SQLite `app_meta`
//! (wall-clock milliseconds), so restarting the app does not reset them. A
//! wait never lasts longer than the longest step, even if the clock is set
//! back.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use maekon_core::reauth::ReauthOutcome;
use maekon_storage::sqlite::SqliteStorage;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::ipc_error::IpcError;
use crate::reauth::pin::{verify_pin, REAUTH_PIN_HASH_KEY};

/// The `app_meta` key holding the wrong-PIN record.
pub(crate) const REAUTH_PIN_ATTEMPTS_KEY: &str = "reauth_pin_attempts";

/// Wrong PINs in a row that are answered without a wait.
pub(crate) const FREE_ATTEMPTS: u32 = 4;

/// The wait after each further wrong PIN: the fifth wrong PIN waits 30
/// seconds, then 1, 5 and 15 minutes, then one hour for every wrong PIN
/// after that.
pub(crate) const LOCKOUT_STEPS: [Duration; 5] = [
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(300),
    Duration::from_secs(900),
    LONGEST_STEP,
];

/// The last and longest step. No wait lasts longer, even if the clock is set
/// back.
const LONGEST_STEP: Duration = Duration::from_secs(3600);

/// The detail of a wrong-PIN `Failed` outcome.
pub(crate) const INCORRECT_PIN: &str = "incorrect PIN";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct PinAttempts {
    /// Wrong PINs since the last success or PIN change.
    failures: u32,
    /// When PIN attempts are accepted again (Unix milliseconds).
    locked_until_ms: Option<u64>,
}

impl PinAttempts {
    /// Reads the stored record. An unreadable record counts as if the free
    /// attempts were used up, so the next wrong PIN starts a wait while a
    /// correct one still clears it.
    fn load(storage: &SqliteStorage) -> Self {
        storage
            .get_meta(REAUTH_PIN_ATTEMPTS_KEY)
            .map_or_else(Self::default, |raw| {
                serde_json::from_str(&raw).unwrap_or(Self {
                    failures: FREE_ATTEMPTS,
                    locked_until_ms: None,
                })
            })
    }

    fn save(self, storage: &SqliteStorage) -> Result<(), IpcError> {
        let raw = serde_json::to_string(&self).map_err(|error| {
            IpcError::new(
                "internal.generic",
                format!("PIN attempt record serialization failed: {error}"),
            )
        })?;
        storage
            .set_meta_checked(REAUTH_PIN_ATTEMPTS_KEY, &raw)
            .map_err(IpcError::from)
    }

    /// The rest of the current wait at `now_ms`, capped at the longest step.
    fn wait_left(self, now_ms: u64) -> Option<Duration> {
        let left = self.locked_until_ms?.checked_sub(now_ms)?;
        (left > 0).then(|| Duration::from_millis(left).min(LONGEST_STEP))
    }

    /// Counts one more wrong PIN at `now_ms` and returns the wait it starts.
    fn record_failure(&mut self, now_ms: u64) -> Option<Duration> {
        self.failures = self.failures.saturating_add(1);
        let wait = wait_after(self.failures)?;
        self.locked_until_ms = Some(now_ms.saturating_add(millis(wait)));
        Some(wait)
    }
}

/// The wait that follows the `failures`-th wrong PIN in a row.
fn wait_after(failures: u32) -> Option<Duration> {
    let step = failures.checked_sub(FREE_ATTEMPTS + 1)?;
    let step = usize::try_from(step).unwrap_or(usize::MAX);
    Some(LOCKOUT_STEPS.get(step).copied().unwrap_or(LONGEST_STEP))
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Unix milliseconds of `now`; a clock before 1970 reads as 0.
fn unix_millis(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, millis)
}

fn clear(storage: &SqliteStorage) -> Result<(), IpcError> {
    if storage.get_meta(REAUTH_PIN_ATTEMPTS_KEY).is_none() {
        return Ok(());
    }
    storage
        .delete_meta_checked(REAUTH_PIN_ATTEMPTS_KEY)
        .map_err(IpcError::from)
}

/// Checks PINs one at a time so parallel attempts cannot all read the same
/// count before any of them records a failure.
#[derive(Debug, Default)]
pub struct PinAttemptLimiter {
    serial: Mutex<()>,
}

impl PinAttemptLimiter {
    /// Checks `pin` against the stored verifier unless PIN attempts are
    /// waiting out a lockout (CPU-intensive Argon2 — the caller runs this in
    /// `spawn_blocking`).
    ///
    /// - no PIN enrolled → `Unsupported` (nothing is counted)
    /// - waiting → `LockedOut(seconds left)`, without checking the PIN
    /// - correct → `Authenticated`, and the count is cleared
    /// - wrong → `Failed`, or `LockedOut` when this failure starts a wait
    ///
    /// A failure is recorded before the answer is returned; if it cannot be
    /// stored the attempt fails with an error instead of going uncounted.
    pub(crate) fn verify(
        &self,
        storage: &SqliteStorage,
        pin: &str,
        now: SystemTime,
    ) -> Result<ReauthOutcome, IpcError> {
        let _serial = self.serial.lock();
        let Some(stored) = storage
            .get_meta(REAUTH_PIN_HASH_KEY)
            .filter(|value| !value.trim().is_empty())
        else {
            return Ok(ReauthOutcome::Unsupported);
        };
        let now_ms = unix_millis(now);
        let mut attempts = PinAttempts::load(storage);
        if let Some(wait) = attempts.wait_left(now_ms) {
            return Ok(ReauthOutcome::locked_out(wait));
        }
        if verify_pin(pin, &stored) {
            clear(storage)?;
            return Ok(ReauthOutcome::Authenticated);
        }
        let wait = attempts.record_failure(now_ms);
        attempts.save(storage)?;
        Ok(wait.map_or_else(
            || ReauthOutcome::Failed(INCORRECT_PIN.to_string()),
            ReauthOutcome::locked_out,
        ))
    }

    /// Clears the wrong-PIN count: after a successful biometric
    /// re-authentication, or when the PIN is replaced or removed.
    pub(crate) fn reset(&self, storage: &SqliteStorage) -> Result<(), IpcError> {
        let _serial = self.serial.lock();
        clear(storage)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reauth::pin::hash_pin;

    const PIN: &str = "2468";
    const WRONG: &str = "0000";

    fn storage_with_pin() -> SqliteStorage {
        let storage = SqliteStorage::open_in_memory(30).expect("in-memory storage");
        let phc = hash_pin(PIN).expect("hash");
        storage
            .set_meta_checked(REAUTH_PIN_HASH_KEY, &phc)
            .expect("store PIN");
        storage
    }

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000 + secs)
    }

    fn stored(storage: &SqliteStorage) -> Option<PinAttempts> {
        storage
            .get_meta(REAUTH_PIN_ATTEMPTS_KEY)
            .map(|raw| serde_json::from_str(&raw).expect("record"))
    }

    fn incorrect() -> ReauthOutcome {
        ReauthOutcome::Failed(INCORRECT_PIN.to_string())
    }

    fn fail_free_attempts(limiter: &PinAttemptLimiter, storage: &SqliteStorage, now: SystemTime) {
        for _ in 0..FREE_ATTEMPTS {
            assert_eq!(limiter.verify(storage, WRONG, now).unwrap(), incorrect());
        }
    }

    #[test]
    fn waits_follow_the_steps_after_the_free_attempts() {
        assert_eq!(wait_after(0), None);
        assert_eq!(wait_after(FREE_ATTEMPTS), None);
        assert_eq!(wait_after(FREE_ATTEMPTS + 1), Some(Duration::from_secs(30)));
        assert_eq!(wait_after(FREE_ATTEMPTS + 2), Some(Duration::from_secs(60)));
        assert_eq!(
            wait_after(FREE_ATTEMPTS + 3),
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            wait_after(FREE_ATTEMPTS + 4),
            Some(Duration::from_secs(900))
        );
        assert_eq!(
            wait_after(FREE_ATTEMPTS + 5),
            Some(Duration::from_secs(3600))
        );
        assert_eq!(
            wait_after(FREE_ATTEMPTS + 6),
            Some(Duration::from_secs(3600))
        );
        assert_eq!(wait_after(u32::MAX), Some(Duration::from_secs(3600)));
    }

    #[test]
    fn the_fifth_wrong_pin_starts_a_wait_that_refuses_even_the_right_pin() {
        let storage = storage_with_pin();
        let limiter = PinAttemptLimiter::default();
        fail_free_attempts(&limiter, &storage, at(0));

        assert_eq!(
            limiter.verify(&storage, WRONG, at(0)).unwrap(),
            ReauthOutcome::LockedOut(30)
        );
        // The right PIN is not checked while the wait runs.
        assert_eq!(
            limiter.verify(&storage, PIN, at(10)).unwrap(),
            ReauthOutcome::LockedOut(20)
        );
        // A refused attempt is not counted.
        assert_eq!(stored(&storage).unwrap().failures, FREE_ATTEMPTS + 1);
        assert_eq!(
            limiter.verify(&storage, PIN, at(30)).unwrap(),
            ReauthOutcome::Authenticated
        );
        assert_eq!(stored(&storage), None, "a success clears the count");
    }

    #[test]
    fn each_further_wrong_pin_waits_longer() {
        let storage = storage_with_pin();
        let limiter = PinAttemptLimiter::default();
        fail_free_attempts(&limiter, &storage, at(0));

        let mut now = 0;
        for expected in [30, 60, 300, 900, 3600, 3600] {
            assert_eq!(
                limiter.verify(&storage, WRONG, at(now)).unwrap(),
                ReauthOutcome::LockedOut(expected)
            );
            now += expected;
        }
    }

    #[test]
    fn a_restart_does_not_reset_the_count() {
        let storage = storage_with_pin();
        fail_free_attempts(&PinAttemptLimiter::default(), &storage, at(0));

        // A new limiter reads the same storage, as after relaunching the app.
        let relaunched = PinAttemptLimiter::default();
        assert_eq!(
            relaunched.verify(&storage, WRONG, at(1)).unwrap(),
            ReauthOutcome::LockedOut(30)
        );
        assert_eq!(
            PinAttemptLimiter::default()
                .verify(&storage, PIN, at(2))
                .unwrap(),
            ReauthOutcome::LockedOut(29)
        );
    }

    #[test]
    fn setting_the_clock_back_cannot_stretch_a_wait() {
        let storage = storage_with_pin();
        let limiter = PinAttemptLimiter::default();
        fail_free_attempts(&limiter, &storage, at(1_000_000));
        assert_eq!(
            limiter.verify(&storage, WRONG, at(1_000_000)).unwrap(),
            ReauthOutcome::LockedOut(30)
        );
        // Ten days earlier, the stored end is far away; the wait is capped.
        assert_eq!(
            limiter.verify(&storage, PIN, at(136_000)).unwrap(),
            ReauthOutcome::LockedOut(3600)
        );
    }

    #[test]
    fn the_last_millisecond_of_a_wait_still_refuses() {
        let record = PinAttempts {
            failures: FREE_ATTEMPTS + 1,
            locked_until_ms: Some(10_000),
        };
        assert_eq!(record.wait_left(9_999), Some(Duration::from_millis(1)));
        assert_eq!(record.wait_left(10_000), None);
        assert_eq!(record.wait_left(10_001), None);
        assert_eq!(PinAttempts::default().wait_left(0), None);
    }

    #[test]
    fn a_correct_pin_before_any_wait_clears_the_count() {
        let storage = storage_with_pin();
        let limiter = PinAttemptLimiter::default();
        fail_free_attempts(&limiter, &storage, at(0));
        assert_eq!(
            limiter.verify(&storage, PIN, at(0)).unwrap(),
            ReauthOutcome::Authenticated
        );
        assert_eq!(stored(&storage), None);
        fail_free_attempts(&limiter, &storage, at(1));
    }

    #[test]
    fn reset_clears_the_count_and_the_wait() {
        let storage = storage_with_pin();
        let limiter = PinAttemptLimiter::default();
        fail_free_attempts(&limiter, &storage, at(0));
        assert_eq!(
            limiter.verify(&storage, WRONG, at(0)).unwrap(),
            ReauthOutcome::LockedOut(30)
        );

        limiter.reset(&storage).unwrap();
        assert_eq!(stored(&storage), None);
        assert_eq!(
            limiter.verify(&storage, PIN, at(1)).unwrap(),
            ReauthOutcome::Authenticated
        );
        // Resetting with nothing stored is fine too.
        limiter.reset(&storage).unwrap();
    }

    #[test]
    fn an_unreadable_record_uses_up_the_free_attempts() {
        let storage = storage_with_pin();
        storage
            .set_meta_checked(REAUTH_PIN_ATTEMPTS_KEY, "not a record")
            .unwrap();
        let limiter = PinAttemptLimiter::default();
        assert_eq!(
            limiter.verify(&storage, WRONG, at(0)).unwrap(),
            ReauthOutcome::LockedOut(30)
        );

        storage
            .set_meta_checked(REAUTH_PIN_ATTEMPTS_KEY, "not a record")
            .unwrap();
        assert_eq!(
            limiter.verify(&storage, PIN, at(0)).unwrap(),
            ReauthOutcome::Authenticated
        );
    }

    #[test]
    fn without_an_enrolled_pin_nothing_is_checked_or_counted() {
        let storage = SqliteStorage::open_in_memory(30).expect("in-memory storage");
        let limiter = PinAttemptLimiter::default();
        for _ in 0..=FREE_ATTEMPTS {
            assert_eq!(
                limiter.verify(&storage, WRONG, at(0)).unwrap(),
                ReauthOutcome::Unsupported
            );
        }
        assert_eq!(stored(&storage), None);
    }

    #[test]
    fn parallel_wrong_pins_are_all_counted() {
        let storage = storage_with_pin();
        let limiter = PinAttemptLimiter::default();
        let outcomes: Vec<ReauthOutcome> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..FREE_ATTEMPTS + 4)
                .map(|_| scope.spawn(|| limiter.verify(&storage, WRONG, at(0)).unwrap()))
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("attempt thread"))
                .collect()
        });

        let wrong = outcomes.iter().filter(|o| **o == incorrect()).count();
        assert_eq!(wrong, FREE_ATTEMPTS as usize, "{outcomes:?}");
        assert!(
            outcomes
                .iter()
                .all(|o| *o == incorrect() || *o == ReauthOutcome::LockedOut(30)),
            "{outcomes:?}"
        );
        assert_eq!(stored(&storage).unwrap().failures, FREE_ATTEMPTS + 1);
    }

    #[test]
    fn clock_before_1970_reads_as_zero() {
        assert_eq!(unix_millis(UNIX_EPOCH - Duration::from_secs(5)), 0);
        assert_eq!(
            unix_millis(UNIX_EPOCH + Duration::from_millis(1_234)),
            1_234
        );
    }
}
