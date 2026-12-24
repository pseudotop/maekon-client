//! Small action-conditioned predictions for this fixture only.
//! Cost and likelihood are assumptions. No scenario outcomes enter this model.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
    Fast,
    Inspect,
    Write,
    Verify,
}

impl Step {
    pub(super) fn cost(self) -> u16 {
        match self {
            Self::Fast | Self::Verify => 2,
            Self::Inspect => 6,
            Self::Write => 3,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Phase {
    Seeking,
    Bound,
    Pending,
    Done,
}

#[derive(Clone, Copy)]
pub(super) struct State {
    pub phase: Phase,
    pub small: bool,
    pub fast_failed: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Search {
    Greedy,
    Three,
    Four,
    NoCue,
    NoHistory,
}

impl State {
    // Forecast the observable progress of a hypothetical success and failure.
    // The real surface and its journal stay outside the search.
    fn predict(self, action: Step) -> (f64, Self, Option<Self>) {
        let (chance, phase) = match action {
            Step::Fast => (if self.small { 0.60 } else { 0.97 }, Phase::Bound),
            Step::Inspect => (0.99, Phase::Bound),
            Step::Write => (1.0, Phase::Pending),
            Step::Verify => (1.0, Phase::Done),
        };
        let failure = (action == Step::Fast).then_some(Self {
            fast_failed: true,
            ..self
        });
        (chance, Self { phase, ..self }, failure)
    }

    fn value(self) -> f64 {
        match self.phase {
            Phase::Seeking => 0.0,
            Phase::Bound => 8.0,
            Phase::Pending => 16.0,
            Phase::Done => 100.0,
        }
    }

    fn best(self, remaining: u16, depth: u8) -> (Option<Step>, f64) {
        if depth == 0 {
            return (None, self.value());
        }
        let (options, reserve): (&[Step], u16) = match self.phase {
            Phase::Seeking if self.fast_failed => {
                (&[Step::Inspect], Step::Write.cost() + Step::Verify.cost())
            }
            Phase::Seeking => (
                &[Step::Fast, Step::Inspect],
                Step::Write.cost() + Step::Verify.cost(),
            ),
            Phase::Bound => (&[Step::Write], Step::Verify.cost()),
            Phase::Pending => (&[Step::Verify], 0),
            Phase::Done => return (None, self.value()),
        };
        let mut best = (None, self.value());
        for &action in options {
            let cost = action.cost();
            if remaining < cost + reserve {
                continue;
            }
            let (chance, success, failure) = self.predict(action);
            let future = |s: State| s.best(remaining - cost, depth - 1).1;
            let value = chance * future(success) + (1.0 - chance) * failure.map_or(0.0, future)
                - f64::from(cost);
            if value > best.1 {
                best = (Some(action), value);
            }
        }
        best
    }
}

impl Search {
    pub(super) fn next(self, mut state: State, remaining: u16) -> Option<Step> {
        match self {
            Self::NoCue => state.small = false,
            // Remove soft history only. Never erase a write or its pending status.
            Self::NoHistory => state.fast_failed = false,
            _ => {}
        }
        let depth = match self {
            Self::Greedy => 1,
            Self::Four => 4,
            _ => 3,
        };
        state.best(remaining, depth).0
    }
}

#[test]
fn depth_cue_and_past_failure_change_the_first_step_without_future_answers() {
    let clear = State {
        phase: Phase::Seeking,
        small: false,
        fast_failed: false,
    };
    let small = State {
        small: true,
        ..clear
    };
    let failed = State {
        fast_failed: true,
        ..clear
    };
    assert_eq!(Search::Three.next(clear, 11), Some(Step::Fast));
    assert_eq!(Search::Greedy.next(small, 11), Some(Step::Fast));
    assert_eq!(Search::Three.next(small, 11), Some(Step::Inspect));
    assert_eq!(Search::NoCue.next(small, 11), Some(Step::Fast));
    assert_eq!(Search::Three.next(failed, 11), Some(Step::Inspect));
    assert_eq!(Search::NoHistory.next(failed, 11), Some(Step::Fast));
    assert_eq!(Search::Three.next(small, 7), Some(Step::Fast));
    assert_eq!(Search::Three.next(small, 6), None);
    let written = State {
        phase: Phase::Pending,
        ..clear
    };
    assert_eq!(Search::NoHistory.next(written, 11), Some(Step::Verify));
    assert_eq!(Search::Three.next(written, 1), None);
    assert_eq!(
        Search::Three.next(
            State {
                phase: Phase::Done,
                ..clear
            },
            11
        ),
        None
    );
}
