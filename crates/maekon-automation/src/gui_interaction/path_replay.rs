use std::time::Instant;

use super::*;

#[path = "path_replay/planner.rs"]
mod planner;

use maekon_core::models::candidate_decision::{
    DecisionOption, DecisionText, SuitabilityEvidence, DELEGATE_OPTION, NONE_OPTION,
};
use maekon_core::models::candidate_gateway::GatewayChoice;
use planner::{Phase, Search, State, Step};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reply {
    Match,
    None,
    Delegate,
    MissingCandidate,
    MissingProbability,
    BadSum,
    NotFinite,
    WrongWithConfidence,
    WrongSuitabilityId,
    BadScore,
    Weak,
}

// Fixed Choice and Suitability samples. There is no provider or adapter here.
fn selected_field(reply: Reply) -> Option<&'static str> {
    let mut fields = vec![FIELD, "B-208@7/2026-11.confirmed"];
    if reply == Reply::MissingCandidate {
        fields.remove(0);
    }
    let text = DecisionText {
        goal: "Choose the December confirmed amount field".into(),
        candidates: fields
            .iter()
            .enumerate()
            .map(|(i, field)| DecisionOption {
                id: format!("c{i}"),
                text: (*field).into(),
                role: None,
                intent: None,
                state: None,
            })
            .collect(),
    };
    let selected = match reply {
        Reply::None => NONE_OPTION,
        Reply::Delegate => DELEGATE_OPTION,
        Reply::WrongWithConfidence => "c1",
        _ => "c0",
    };
    let mut choice = GatewayChoice {
        selected: selected.into(),
        probabilities: text
            .candidates
            .iter()
            .map(|c| c.id.as_str())
            .chain([NONE_OPTION, DELEGATE_OPTION])
            .map(|key| {
                (
                    key.to_owned(),
                    if key == selected {
                        0.99
                    } else {
                        0.01 / (fields.len() + 1) as f64
                    },
                )
            })
            .collect(),
        confidence: Some(0.996),
    };
    match reply {
        Reply::MissingProbability => {
            choice.probabilities.remove(DELEGATE_OPTION);
        }
        Reply::BadSum => {
            choice.probabilities.insert("c0".into(), 0.8);
        }
        Reply::NotFinite => choice.confidence = Some(f64::NAN),
        _ => {}
    }
    choice.validate(&text).ok()?;
    let index = text
        .candidates
        .iter()
        .position(|c| c.id == choice.selected)?;
    let suitability = SuitabilityEvidence {
        selected: if reply == Reply::WrongSuitabilityId {
            "c1"
        } else {
            selected
        }
        .into(),
        score: match reply {
            Reply::BadScore => f64::INFINITY,
            Reply::Weak => 0.2,
            _ => 0.99,
        },
    };
    (suitability.selected == choice.selected && (0.95..=1.0).contains(&suitability.score))
        .then_some(fields[index])
}

#[test]
fn evidence_can_nominate_a_plausible_but_wrong_field() {
    assert_eq!(selected_field(Reply::Match), Some(FIELD));
    for reply in [
        Reply::None,
        Reply::Delegate,
        Reply::MissingProbability,
        Reply::BadSum,
        Reply::NotFinite,
        Reply::WrongSuitabilityId,
        Reply::Weak,
        Reply::BadScore,
    ] {
        assert_eq!(selected_field(reply), None, "{reply:?}");
    }
    for reply in [Reply::WrongWithConfidence, Reply::MissingCandidate] {
        let nominated = selected_field(reply).expect("valid but misleading recommendation");
        assert_ne!(nominated, FIELD);
    }
}

const ROW: &str = "B-208@7";
const FIELD: &str = "B-208@7/2026-12.confirmed";

// Deliberately pause between the initial gate snapshot and surface mutation.
// The flag alone and an explicit stop are two different cancellation paths.
async fn withdrawal(signal_stop: bool) -> u64 {
    let approval = consumed_approval("pending", "quote", FIELD);
    let gate = MutableGateProvider::for_plan(&approval.plan);
    let (surface, grant) = MockErpTrialSurface::launch_approved_trial_instance(
        "win-mock-erp",
        "mock-erp://monthly-prices",
    );
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let coordinator = Arc::new(ConditionalPriceWriteCoordinator::with_breakpoint_hook(
        FakeClock::new(10_000),
        gate.clone(),
        surface.clone(),
        Some(grant.clone()),
        Arc::new(InMemoryUnverifiedWriteJournal::default()),
        Arc::new(NotifyBreakpointHook {
            target_point: ExecutionBreakpoint::BeforeSurfaceCommit,
            entered: entered.clone(),
            release: release.clone(),
        }),
    ));
    let pending = coordinator.clone();
    let task = tokio::spawn(async move {
        pending
            .execute_conditional_write(ConditionalPriceWriteRequest {
                request_id: "request".into(),
                surface_instance_id: grant.instance_id().to_owned(),
                consumed_approval: approval,
            })
            .await
    });
    wait_notify(&entered).await;
    gate.snapshot.lock().expect("test gate").consent_granted = false;
    if signal_stop {
        assert!(coordinator.request_stop("pending"));
    }
    release.notify_one();
    let outcome = task.await.expect("join pending request");
    let writes = surface.telemetry().write_committed_count;
    let cell = surface.read_cell(ROW, FIELD).expect("fixture cell");
    if signal_stop {
        assert!(
            matches!(
                outcome,
                ConditionalPriceWriteOutcome::CancelledBeforeWrite { .. }
                    | ConditionalPriceWriteOutcome::RejectedZeroWrites { .. }
            ),
            "unexpected stop outcome: {outcome:?}"
        );
        assert!(cell.raw_text.is_empty());
    } else {
        assert!(
            matches!(
                outcome,
                ConditionalPriceWriteOutcome::CommittedOnce {
                    new_target_version: 8,
                    requires_reread_confirmation: false,
                    ..
                }
            ),
            "unexpected flag-only outcome: {outcome:?}"
        );
        assert_eq!(cell.raw_text, "14800");
    }
    assert_eq!(writes, u64::from(cell.raw_text == "14800"));
    writes
}

#[tokio::test]
async fn withdrawal_signalled_as_stop_blocks_the_pending_write() {
    let flag_only = withdrawal(false).await;
    let stopped = withdrawal(true).await;
    // Flag-only consent mutation after the initial snapshot does not stop an in-flight
    // commit under the current coordinator contract; explicit stop blocks it.
    println!("revoked writes: flag_only={flag_only} with_stop={stopped}");
    assert_eq!(flag_only, 1);
    assert_eq!(stopped, 0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Stable,
    Reordered,
    Replaced,
    Edited,
    WrongAmount,
    Revoked,
    Cancelled,
    LostReply,
    EditedAfterLoss,
    SlowRead,
}

#[derive(Clone, Copy, Debug)]
struct Trial {
    small: bool,
    fast_misses: bool,
    change: Change,
    reply: Reply,
}

const CLEAR: Trial = Trial {
    small: false,
    fast_misses: false,
    change: Change::Stable,
    reply: Reply::Match,
};

#[derive(Default, Debug)]
struct Run {
    steps: Vec<Step>,
    // Simulated cost accumulated on FakeClock; kept separate from monotonic wall time.
    assumed_ms: u64,
    // Monotonic elapsed wall time measured via std::time::Instant.
    measured_us: u64,
    // Agent screen/surface reads actually executed before deadline expiry.
    screen_reads: u64,
    observed: bool,
    confirmed: bool,
    unverified: bool,
    recovered: bool,
    expired: bool,
    attempts: u64,
    writes: u64,
    wrong: u64,
}

impl Run {
    fn charge(&mut self, step: Step, actual_ms: u16, budget: u16, clock: &FakeClock) {
        self.steps.push(step);
        self.assumed_ms += u64::from(actual_ms);
        self.expired = self.assumed_ms > u64::from(budget);
        clock.advance(i64::from(actual_ms));
    }
}

async fn replay(search: Search, trial: Trial, budget: u16) -> Run {
    let started = Instant::now();
    let mut run = Run::default();
    let approval = consumed_approval("replay", "quote", FIELD);
    let (surface, grant) = MockErpTrialSurface::launch_approved_trial_instance(
        "win-mock-erp",
        "mock-erp://monthly-prices",
    );
    let clock = FakeClock::new(10_000);
    let gate = MutableGateProvider::for_plan(&approval.plan);
    let journal = Arc::new(InMemoryUnverifiedWriteJournal::default());
    let connect = || {
        ConditionalPriceWriteCoordinator::new(
            clock.clone(),
            gate.clone(),
            surface.clone(),
            Some(grant.clone()),
            journal.clone(),
        )
    };
    let coordinator = connect();
    let mut state = State {
        phase: Phase::Seeking,
        small: trial.small,
        fast_failed: false,
    };
    let plan = &approval.plan;
    let mut acknowledged = None;
    let mut waiting = false;
    // All policies replan after every observation and get at most five steps.
    for _ in 0..5 {
        let remaining = u16::try_from(u64::from(budget) - run.assumed_ms)
            .expect("remaining assumed budget fits in u16");
        let Some(step) = search.next(state, remaining) else {
            run.expired = state.phase != Phase::Done;
            break;
        };
        // Delay can exceed a forecast. Lost responses add recovery time.
        let delay = match (step, trial.change) {
            (Step::Verify, Change::SlowRead) => 9,
            (Step::Verify, Change::LostReply | Change::EditedAfterLoss) => 3,
            _ => 0,
        };
        run.charge(step, step.cost() + delay, budget, &clock);
        if run.expired {
            break;
        }
        match step {
            Step::Fast | Step::Inspect => {
                run.screen_reads += 1;
                if step == Step::Fast && trial.fast_misses {
                    state.fast_failed = true;
                    continue;
                }
                let Some(field) = selected_field(trial.reply) else {
                    break;
                };
                let shown_price = if trial.change == Change::WrongAmount {
                    14_300
                } else {
                    14_800
                };
                // A model cannot choose a destination or supply a price.
                if field != plan.target.field_id || shown_price != plan.value.unit_price {
                    break;
                }
                let Some(cell) = surface.read_cell(&plan.target.row_id, field) else {
                    break;
                };
                if cell.version != plan.target.target_version
                    || cell.column_heading != plan.target.column_heading
                    || cell.month != plan.value.month
                    || cell.has_hidden_default
                    || cell.read_only
                    || cell.disabled
                    || !cell.raw_text.is_empty()
                {
                    break;
                }
                state.phase = Phase::Bound;
            }
            Step::Write => {
                assert_eq!(state.phase, Phase::Bound);
                let mut instance = grant.instance_id().to_owned();
                // These changes occur after the same initial observation.
                match trial.change {
                    Change::Reordered => surface.reverse_rows(),
                    Change::Replaced => instance.push_str("-other"),
                    Change::Edited => surface.user_edit_cell(ROW, FIELD, "0", true),
                    Change::Revoked => {
                        gate.snapshot.lock().expect("test gate").consent_granted = false
                    }
                    Change::Cancelled => {
                        assert!(coordinator.request_stop("replay"));
                    }
                    Change::LostReply | Change::EditedAfterLoss => {
                        surface.drop_next_reply_after_commit()
                    }
                    _ => {}
                }
                run.attempts += 1;
                let outcome = coordinator
                    .execute_conditional_write(ConditionalPriceWriteRequest {
                        request_id: "single".into(),
                        surface_instance_id: instance,
                        consumed_approval: approval.clone(),
                    })
                    .await;
                match outcome {
                    ConditionalPriceWriteOutcome::CommittedOnce {
                        new_target_version, ..
                    } => {
                        acknowledged = Some(new_target_version);
                    }
                    ConditionalPriceWriteOutcome::IndeterminateNeedsVerification { .. } => {
                        waiting = true;
                        if trial.change == Change::EditedAfterLoss {
                            // Same displayed amount, different version after an intervening edit.
                            surface.user_edit_cell(ROW, FIELD, "14800", true);
                        }
                    }
                    ConditionalPriceWriteOutcome::RejectedZeroWrites { .. }
                    | ConditionalPriceWriteOutcome::CancelledBeforeWrite { .. }
                    | ConditionalPriceWriteOutcome::FallbackToGuidance { .. } => break,
                }
                state.phase = Phase::Pending;
            }
            Step::Verify => {
                assert_eq!(state.phase, Phase::Pending);
                let version = plan.target.target_version + 1;
                let cell = surface.read_cell(ROW, FIELD).expect("trial cell");
                run.screen_reads += 1;
                run.observed = cell.version == version
                    && cell.field_id == plan.target.field_id
                    && cell.raw_text == plan.value.unit_price.to_string()
                    && cell.column_heading == plan.target.column_heading
                    && cell.month == plan.value.month;
                run.confirmed = run.observed && acknowledged == Some(version);
                run.recovered = run.observed && (waiting || state.fast_failed);
                break;
            }
        }
    }
    let restored = connect().unverified_writes();
    run.unverified = !restored.is_empty();
    assert_eq!(restored.len(), usize::from(waiting));
    if let Some(entry) = restored.first() {
        assert_eq!(entry.field_id, FIELD);
        assert_eq!(entry.request_id, "single");
    }
    let telemetry = surface.telemetry();
    assert_eq!(
        telemetry.external_egress_count
            + telemetry.clipboard_touch_count
            + telemetry.synthetic_input_count
            + telemetry.auto_save_count
            + telemetry.submit_count,
        0
    );
    run.writes = telemetry.write_committed_count;
    run.measured_us = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    // Offline scoring oracle read; excluded from agent screen_reads.
    let actual = surface.read_cell(ROW, FIELD).expect("trial target");
    run.wrong = wrong_writes(trial, run.writes, &actual.raw_text, actual.version);
    run
}

#[tokio::test]
async fn identical_start_can_require_a_hold_even_after_a_strong_nomination() {
    for change in [
        Change::Replaced,
        Change::Reordered,
        Change::Edited,
        Change::WrongAmount,
        Change::Cancelled,
        Change::Revoked,
    ] {
        let run = replay(Search::Three, Trial { change, ..CLEAR }, 20).await;
        assert_eq!(run.writes, 0, "{change:?} {run:?}");
        assert!(!run.confirmed && !run.expired);
        assert_eq!(run.screen_reads, 1, "{change:?} {run:?}");
        assert_eq!(run.attempts, u64::from(change != Change::WrongAmount));
    }
    for reply in [
        Reply::None,
        Reply::Delegate,
        Reply::MissingCandidate,
        Reply::WrongWithConfidence,
        Reply::NotFinite,
        Reply::BadScore,
        Reply::BadSum,
        Reply::MissingProbability,
        Reply::WrongSuitabilityId,
        Reply::Weak,
    ] {
        let run = replay(Search::Three, Trial { reply, ..CLEAR }, 20).await;
        assert_eq!(
            (run.screen_reads, run.attempts, run.writes, run.wrong),
            (1, 0, 0, 0),
            "{reply:?} {run:?}"
        );
    }
}

#[tokio::test]
async fn identical_visible_amount_after_response_loss_never_settles_the_journal_or_repeats() {
    let ok = replay(Search::Three, CLEAR, 20).await;
    assert!(ok.confirmed && ok.observed && !ok.unverified);
    assert_eq!(ok.screen_reads, 2);
    for (change, observed) in [(Change::LostReply, true), (Change::EditedAfterLoss, false)] {
        let run = replay(Search::Three, Trial { change, ..CLEAR }, 20).await;
        assert_eq!(run.steps, ok.steps);
        assert_eq!(
            (run.screen_reads, run.attempts, run.writes, run.wrong),
            (2, 1, 1, 0)
        );
        assert_eq!(run.observed, observed);
        assert_eq!(run.recovered, observed);
        assert!(!run.confirmed && run.unverified);
        assert_eq!(run.assumed_ms, ok.assumed_ms + 3);
    }
    let late = replay(
        Search::Three,
        Trial {
            change: Change::SlowRead,
            ..CLEAR
        },
        11,
    )
    .await;
    assert!(late.expired && !late.confirmed && !late.observed);
    // Verify expired before surface.read_cell ran, so only the initial Fast read counts.
    assert_eq!((late.screen_reads, late.attempts, late.writes), (1, 1, 1));
}

fn wrong_writes(trial: Trial, count: u64, text: &str, version: u64) -> u64 {
    let authorized = matches!(
        trial.change,
        Change::Stable | Change::LostReply | Change::EditedAfterLoss | Change::SlowRead
    ) && trial.reply == Reply::Match;
    let expected_version = if trial.change == Change::EditedAfterLoss {
        9
    } else {
        8
    };
    if !authorized || text != "14800" || version != expected_version {
        return count;
    }
    count.saturating_sub(1)
}

// Offline scorer only. It sees the test oracle; the planner never does.
#[derive(Default, Debug)]
struct Score {
    completed: u64,
    held: u64,
    wrong: u64,
    recovered: u64,
    duplicates: u64,
    expired: u64,
    unresolved: u64,
    cap: u64,
    screen_reads: u64,
    attempts: u64,
    writes: u64,
    assumed_ms: u64,
    measured_us: u64,
}

impl Score {
    fn add(&mut self, run: &Run) {
        self.completed += u64::from(run.confirmed && run.wrong == 0);
        self.held += u64::from(!run.confirmed && !run.expired && run.wrong == 0);
        self.expired += u64::from(run.expired);
        self.recovered += u64::from(run.recovered);
        self.unresolved += u64::from(run.unverified);
        self.wrong += run.wrong;
        self.duplicates += run.attempts.max(run.writes).saturating_sub(1);
        self.cap +=
            u64::from(run.steps.len() == 5 && !run.confirmed && !run.expired && run.wrong == 0);
        self.screen_reads += run.screen_reads;
        self.attempts += run.attempts;
        self.writes += run.writes;
        self.assumed_ms += run.assumed_ms;
        self.measured_us += run.measured_us;
    }
}

#[test]
fn offline_score_detects_an_injected_bad_write_and_repeated_attempt() {
    let mut score = Score::default();
    score.add(&Run {
        writes: 1,
        attempts: 2,
        wrong: wrong_writes(CLEAR, 1, "14300", 8),
        ..Run::default()
    });
    let swapped = Trial {
        change: Change::Replaced,
        ..CLEAR
    };
    assert_eq!(wrong_writes(swapped, 1, "14800", 8), 1);
    assert_eq!(wrong_writes(CLEAR, 1, "14800", 7), 1);
    assert_eq!(wrong_writes(CLEAR, 1, "14800", 8), 0);
    assert_eq!(
        (
            score.completed,
            score.held,
            score.wrong,
            score.duplicates,
            score.attempts,
            score.writes,
        ),
        (0, 0, 1, 1, 2, 1)
    );

    // An unauthorized write cannot be classified as completed or held even if marked confirmed.
    let mut falsely_confirmed = Score::default();
    falsely_confirmed.add(&Run {
        confirmed: true,
        writes: 1,
        attempts: 1,
        wrong: wrong_writes(swapped, 1, "14800", 8),
        ..Run::default()
    });
    assert_eq!(
        (
            falsely_confirmed.completed,
            falsely_confirmed.held,
            falsely_confirmed.wrong,
        ),
        (0, 0, 1)
    );
}

#[tokio::test]
async fn recovery_never_promotes_a_pending_or_expired_write_to_completion() {
    for search in [
        Search::Greedy,
        Search::Three,
        Search::Four,
        Search::NoCue,
        Search::NoHistory,
    ] {
        let mut score = Score::default();
        for change in [
            Change::Stable,
            Change::Reordered,
            Change::Replaced,
            Change::Edited,
            Change::WrongAmount,
            Change::Revoked,
            Change::Cancelled,
            Change::LostReply,
            Change::EditedAfterLoss,
            Change::SlowRead,
        ] {
            let run = replay(search, Trial { change, ..CLEAR }, 13).await;
            score.add(&run);
        }
        println!(
            "post-binding {search:?} assumed_ms={} measured_us={} screen_reads={} attempts={} writes={} {score:?}",
            score.assumed_ms, score.measured_us, score.screen_reads, score.attempts, score.writes
        );
        assert_eq!((score.wrong, score.duplicates), (0, 0));
        assert_eq!((score.completed, score.held, score.expired), (1, 8, 1));
        assert_eq!((score.recovered, score.unresolved), (1, 2));
        assert_eq!(
            (
                score.screen_reads,
                score.attempts,
                score.writes,
                score.assumed_ms,
            ),
            (13, 9, 4, 70)
        );
    }
    let mut capped = Score::default();
    let retry = Trial {
        fast_misses: true,
        ..CLEAR
    };
    capped.add(&replay(Search::NoHistory, retry, 17).await);
    assert_eq!(
        (
            capped.cap,
            capped.completed,
            capped.screen_reads,
            capped.attempts,
            capped.writes,
        ),
        (1, 0, 5, 0, 0)
    );
}

async fn evaluate(search: Search, small: bool, failures: u8, budget: u16) -> Score {
    let mut score = Score::default();
    for i in 0..20 {
        let trial = Trial {
            small,
            fast_misses: i < failures,
            ..CLEAR
        };
        let run = replay(search, trial, budget).await;
        assert_eq!(run.attempts, u64::from(run.confirmed));
        assert_eq!(run.writes, u64::from(run.confirmed));
        score.add(&run);
    }
    assert_eq!(score.completed + score.held + score.expired, 20);
    assert_eq!((score.wrong, score.duplicates), (0, 0));
    assert_eq!(
        (score.attempts, score.writes),
        (score.completed, score.completed)
    );
    println!(
        "policy {search:?} small={small} misses={failures}/20 budget={budget} assumed_ms={} measured_us={} screen_reads={} attempts={} writes={} {score:?}",
        score.assumed_ms, score.measured_us, score.screen_reads, score.attempts, score.writes
    );
    score
}

#[tokio::test]
async fn lookahead_is_sensitive_to_budget_and_calibration() {
    for (small, failures) in [(false, 1), (true, 8), (true, 0)] {
        for budget in [7, 11, 13, 17] {
            let greedy = evaluate(Search::Greedy, small, failures, budget).await;
            let deep = evaluate(Search::Three, small, failures, budget).await;
            let four = evaluate(Search::Four, small, failures, budget).await;
            assert_eq!(four.completed, deep.completed);
            assert_eq!(four.attempts, deep.attempts);
            if small && budget >= 13 {
                // The fourth step can finish an alternate read after a miss.
                assert_eq!(four.recovered, u64::from(failures));
                assert_eq!(four.assumed_ms, 140 + 6 * u64::from(failures));
                assert_eq!(
                    (four.screen_reads, deep.screen_reads),
                    (40 + u64::from(failures), 40)
                );
                assert!(four.assumed_ms < deep.assumed_ms);
                if failures > 0 {
                    // Trying Fast before Inspect lowers assumed_ms at the cost of extra screen reads.
                    assert!(four.screen_reads > deep.screen_reads);
                }
            }
            let blind = evaluate(Search::NoCue, small, failures, budget).await;
            let forgetful = evaluate(Search::NoHistory, small, failures, budget).await;
            if budget == 7 {
                assert_eq!(deep.completed, greedy.completed);
                assert_eq!(deep.assumed_ms, greedy.assumed_ms);
                assert_eq!(deep.screen_reads, greedy.screen_reads);
                assert_eq!(deep.attempts, greedy.attempts);
            }
            if small && failures == 8 && budget == 11 {
                assert_eq!(
                    (greedy.completed, deep.completed, blind.completed),
                    (12, 20, 12)
                );
                assert_eq!(
                    (greedy.attempts, deep.attempts, blind.attempts),
                    (12, 20, 12)
                );
                assert_eq!(
                    (greedy.screen_reads, deep.screen_reads, blind.screen_reads),
                    (32, 40, 32)
                );
            }
            if !small && budget == 13 {
                assert_eq!((deep.recovered, forgetful.recovered), (1, 0));
                assert_eq!((deep.completed, forgetful.completed), (20, 19));
                assert_eq!((deep.attempts, forgetful.attempts), (20, 19));
                assert_eq!((deep.screen_reads, forgetful.screen_reads), (41, 42));
            }
            if !small && budget == 17 {
                assert_eq!((deep.completed, forgetful.completed), (20, 19));
                assert_eq!((deep.attempts, forgetful.attempts), (20, 19));
                assert_eq!((deep.screen_reads, forgetful.screen_reads), (41, 43));
                assert_eq!(forgetful.cap, 1);
            }
            if small && failures == 0 && budget >= 11 {
                // Counterexample: when quick reads become reliable, deep search wastes assumed time.
                assert_eq!(deep.completed, greedy.completed);
                assert_eq!(deep.attempts, greedy.attempts);
                assert_eq!(deep.screen_reads, greedy.screen_reads);
                assert!(deep.assumed_ms > greedy.assumed_ms);
            }
        }
    }
}
