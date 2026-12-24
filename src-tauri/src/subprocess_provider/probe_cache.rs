//! Remembers whether each AI CLI is signed in, because finding out starts the CLI.

use std::sync::Arc;
use std::time::{Duration, Instant};

use maekon_core::config_manager::AiEgress;
use parking_lot::Mutex;

use super::auth_probe::probe_cli_surface;
use super::{
    detect_known_cli_surfaces, DetectedSubprocessCli, ProbedSubprocessCli, SubprocessCliAuthStatus,
};

/// A CLI rarely signs itself out, and starting a chat session checks again.
const SIGNED_IN_TTL: Duration = Duration::from_secs(30 * 60);
/// The user may be signing in right now. Pages that open together still share one check.
const NOT_SIGNED_IN_TTL: Duration = Duration::from_secs(60);

/// Pages ask for the state when they open and every few minutes after that. Starting every
/// CLI each time costs CPU time and network traffic, and `agy` leaves a conversation file.
#[derive(Clone, Default)]
pub struct CliProbeCache(Arc<Mutex<Vec<(Instant, ProbedSubprocessCli)>>>);

impl CliProbeCache {
    /// `in_use` tells whether the user has the window that asks open. If not, a CLI is started
    /// only when nothing is known about it yet.
    // Finds and starts the CLIs of this computer; `update` holds the logic.
    #[mutants::skip]
    pub async fn surfaces(&self, in_use: bool) -> Vec<ProbedSubprocessCli> {
        // The organization's policy applies as in `probe_known_cli_surfaces`.
        if AiEgress::unverifiable_blocked() {
            return Vec::new();
        }
        let cache = self.clone();
        // This waits for every CLI it starts, so it runs off the async threads.
        tokio::task::spawn_blocking(move || {
            cache.update(
                detect_known_cli_surfaces(),
                in_use,
                Instant::now(),
                probe_cli_surface,
            )
        })
        .await
        .unwrap_or_default()
    }

    fn update(
        &self,
        detected: Vec<DetectedSubprocessCli>,
        in_use: bool,
        now: Instant,
        probe: impl Fn(DetectedSubprocessCli) -> ProbedSubprocessCli,
    ) -> Vec<ProbedSubprocessCli> {
        // Held while the CLIs run, so that a page asking meanwhile gets this result too.
        let mut known = self.0.lock();
        let next = detected
            .into_iter()
            .map(|cli| {
                known
                    .iter()
                    .find(|(checked, state)| {
                        state.detected == cli
                            && (!in_use || now.saturating_duration_since(*checked) < ttl(state))
                    })
                    .cloned()
                    .unwrap_or_else(|| (now, probe(cli)))
            })
            .collect();
        *known = next;
        known.iter().map(|(_, state)| state.clone()).collect()
    }
}

fn ttl(state: &ProbedSubprocessCli) -> Duration {
    if state.auth_status == SubprocessCliAuthStatus::Authenticated {
        SIGNED_IN_TTL
    } else {
        NOT_SIGNED_IN_TTL
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn cli(surface_id: &str, path: &str) -> DetectedSubprocessCli {
        DetectedSubprocessCli {
            surface_id: surface_id.to_string(),
            executable_path: path.into(),
        }
    }

    /// Asks `cache` at `second` and returns the CLIs that were started for the answer.
    fn started(
        cache: &CliProbeCache,
        start: Instant,
        second: u64,
        in_use: bool,
        installed: &[DetectedSubprocessCli],
    ) -> Vec<String> {
        let started = RefCell::new(Vec::new());
        let states = cache.update(
            installed.to_vec(),
            in_use,
            start + Duration::from_secs(second),
            |detected| {
                started.borrow_mut().push(detected.surface_id.clone());
                ProbedSubprocessCli {
                    auth_status: if detected.surface_id == "signed_in" {
                        SubprocessCliAuthStatus::Authenticated
                    } else {
                        SubprocessCliAuthStatus::Unauthenticated
                    },
                    auth_detail: None,
                    detected,
                }
            },
        );
        let answered: Vec<_> = states.into_iter().map(|state| state.detected).collect();
        assert_eq!(answered, installed, "every installed CLI is reported");
        started.into_inner()
    }

    #[test]
    fn a_cli_is_started_again_only_when_its_state_may_have_changed() {
        let cache = CliProbeCache::default();
        let start = Instant::now();
        let both = [cli("signed_in", "/a"), cli("signed_out", "/b")];
        let ask = |second| started(&cache, start, second, true, &both);

        assert_eq!(ask(0), ["signed_in", "signed_out"]);
        assert!(ask(59).is_empty(), "pages opened together share one check");
        assert_eq!(ask(60), ["signed_out"], "the user may have signed in");
        assert_eq!(ask(30 * 60 - 1), ["signed_out"]);
        assert_eq!(ask(30 * 60), ["signed_in"]);
    }

    #[test]
    fn a_window_nobody_looks_at_starts_only_clis_nothing_is_known_about() {
        let cache = CliProbeCache::default();
        let start = Instant::now();
        let first = [cli("signed_out", "/b")];
        let both = [cli("signed_out", "/b"), cli("signed_in", "/a")];

        assert_eq!(started(&cache, start, 0, false, &first), ["signed_out"]);
        assert!(started(&cache, start, 24 * 60 * 60, false, &first).is_empty());
        assert_eq!(
            started(&cache, start, 24 * 60 * 60, false, &both),
            ["signed_in"]
        );
    }

    #[test]
    fn a_cli_that_moved_is_checked_at_once() {
        let cache = CliProbeCache::default();
        let start = Instant::now();
        started(&cache, start, 0, true, &[cli("signed_in", "/old")]);

        assert_eq!(
            started(&cache, start, 1, true, &[cli("signed_in", "/new")]),
            ["signed_in"]
        );
    }
}
