//! Synthetic replay. Latencies below are assumptions, not device timings.
//! No reader, device, application or user data is accessed.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use maekon_analysis::preparation::{
    Activity, Budget, LocalResource, Offer, Preparation, Reader, Scope,
};

const SCENES: usize = 120;
const INIT_MS: u64 = 42;
const INFER_MS: u64 = 8;
const BYTES: usize = 32 * 1024 * 1024;
const KINDS: [(Activity, Reader); 3] = [
    (Activity::Compose, Reader::Korean),
    (Activity::Review, Reader::Latin),
    (Activity::Calculate, Reader::Digits),
];

#[derive(Clone, Copy, Debug)]
enum Strategy {
    OnDemand,
    Predict,
    RetainAll,
}

#[derive(Clone, Copy, Debug)]
enum Trace {
    Repeated,
    SameApp,
    Irregular,
    Changed,
    Interrupted,
}

struct Input {
    activity: Activity,
    reader: Reader,
    cancelled: bool,
}

fn generate(trace: Trace, mut seed: u32) -> Vec<Input> {
    (0..SCENES)
        .map(|i| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let index = match trace {
                Trace::SameApp => [0, 1, 2, 1][i % 4],
                Trace::Irregular => (seed >> 16) as usize % KINDS.len(),
                Trace::Changed if i >= SCENES / 2 => [2, 1, 0][i % 3],
                _ => i % 3,
            };
            let (activity, reader) = KINDS[index];
            Input {
                activity,
                reader,
                cancelled: matches!(trace, Trace::Interrupted) && i % 23 == 18,
            }
        })
        .collect()
}

struct SyntheticHandle(Reader);
impl LocalResource for SyntheticHandle {
    fn reader(&self) -> Reader {
        self.0
    }
    fn bytes(&self) -> usize {
        BYTES
    }
}

#[derive(Default)]
struct Report {
    waits: Vec<u64>,
    served: Vec<Option<Reader>>,
    foreground: usize,
    prepared: usize,
    wrong: usize,
    discarded: usize,
    hits: usize,
}

fn replay(inputs: &[Input], mode: Strategy) -> Report {
    let mut slot = Preparation::default();
    let mut stats = Report::default();
    let mut session = 1;
    let mut resident = VecDeque::new();
    let mut predicted = None;
    let budget = Budget {
        spare_bytes: BYTES,
        idle_for: Duration::from_millis(50),
        on_power_budget: true,
    };
    let origin = Instant::now();
    let limit = match mode {
        Strategy::RetainAll => 3,
        Strategy::OnDemand | Strategy::Predict => 2,
    };
    for (i, input) in inputs.iter().enumerate() {
        let now = origin + Duration::from_millis(i as u64 * 120);
        if input.cancelled {
            session += 1;
            slot.update(now, None, budget);
            resident.clear();
            stats.discarded += usize::from(predicted.take().is_some());
            stats.served.push(None);
            continue;
        }
        let scope = Some(Scope { session, policy: 1 });
        let actual = input.reader;
        let mut used = None;
        if matches!(mode, Strategy::Predict) {
            used = slot
                .demand(now, scope, input.activity, actual)
                .map(|h: SyntheticHandle| h.reader());
            stats.hits += usize::from(used.is_some());
            stats.wrong += usize::from(predicted.take().is_some_and(|r| r != actual));
        }
        if let Some(index) = resident.iter().position(|r| *r == actual) {
            used = resident.remove(index);
        }
        let cold = used.is_none();
        let reader = used.unwrap_or(actual);
        stats.foreground += usize::from(cold);
        let wait = INFER_MS + u64::from(cold) * INIT_MS;
        stats.waits.push(wait);
        stats.served.push(Some(reader));
        if resident.len() == limit {
            resident.pop_front();
        }
        resident.push_back(reader);
        if matches!(mode, Strategy::Predict) && i + 1 < inputs.len() {
            let after = now + Duration::from_millis(wait);
            if let Some(job) = slot.begin(after, scope, budget, |r| {
                Some(Offer {
                    resident: resident.contains(&r),
                    bytes: BYTES,
                    latency: Duration::from_millis(INIT_MS),
                })
            }) {
                // Keep both ordinary residents until an eligible cold job
                // actually needs a slot. An uncertain forecast costs no space.
                if resident.len() == limit {
                    resident.pop_front();
                }
                let requested = job.reader();
                stats.prepared += 1;
                let finished = after + Duration::from_millis(INIT_MS);
                assert!(slot.finish(
                    finished,
                    scope,
                    budget,
                    job,
                    Some(SyntheticHandle(requested))
                ));
                predicted = Some(requested);
            }
        }
        assert!(
            resident.len() + usize::from(predicted.is_some())
                <= if matches!(mode, Strategy::RetainAll) {
                    3
                } else {
                    2
                }
        );
    }
    stats
}

fn main() {
    println!(
        "scenario mode served mean_ms p95_ms foreground prepared hit wrong discarded output_diffs"
    );
    for trace in [
        Trace::Repeated,
        Trace::SameApp,
        Trace::Irregular,
        Trace::Changed,
        Trace::Interrupted,
    ] {
        let inputs = generate(trace, 14565);
        for mode in [Strategy::OnDemand, Strategy::Predict, Strategy::RetainAll] {
            let mut s = replay(&inputs, mode);
            let changed = inputs
                .iter()
                .zip(&s.served)
                .filter(|(i, r)| **r != (!i.cancelled).then_some(i.reader))
                .count();
            assert_eq!(changed, 0);
            assert_eq!(s.prepared, s.wrong + s.hits + s.discarded);
            s.waits.sort_unstable();
            let n = s.waits.len();
            let mean = s.waits.iter().sum::<u64>() as f64 / n as f64;
            let p95 = s.waits[(n * 95).div_ceil(100) - 1];
            println!(
                "{trace:?} {mode:?} {n} {mean:.2} {p95} {} {} {} {} {} {changed}",
                s.foreground, s.prepared, s.hits, s.wrong, s.discarded
            );
        }
    }
    // Report individual regressions instead of hiding them in a pooled mean.
    let (mut faster, mut slower, mut starts, mut misses) = (0, 0, 0, 0);
    let (mut cold, mut speculative) = (0, 0);
    for seed in 0..256 {
        let inputs = generate(Trace::Irregular, seed);
        let demand = replay(&inputs, Strategy::OnDemand);
        let prepared = replay(&inputs, Strategy::Predict);
        assert_eq!(demand.served, prepared.served);
        faster += usize::from(prepared.foreground < demand.foreground);
        slower += usize::from(prepared.foreground > demand.foreground);
        starts += prepared.prepared;
        misses += prepared.wrong;
        cold += demand.foreground;
        speculative += prepared.foreground;
    }
    println!("irregular runs=256 faster={faster} slower={slower} prepared={starts} wrong={misses} cold_before={cold} cold_after={speculative}");
}
