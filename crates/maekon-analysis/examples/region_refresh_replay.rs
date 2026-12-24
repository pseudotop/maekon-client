//! Synthetic replay. The fixed costs below are assumptions, not device timings.
//! Run with: cargo run -p maekon-analysis --example region_refresh_replay

use maekon_analysis::gui_aggregator::region_refresh::{
    Change, Identity, Lookup, Observation, Refresh, Region, Scope, Target,
};
use maekon_core::models::{dirty_region::DirtyRect, gui_interaction::GuiElementType};

const SCOPE: Scope = Scope {
    session: 1,
    policy: 1,
};
const INSPECT_MS: u64 = 24;
const CHECK_MS: u64 = 2;
const N: usize = 3;

fn field(slot: usize) -> Observation {
    let left = (slot as u32) * 120;
    Observation {
        scope: SCOPE,
        target: Target {
            id: Identity {
                process: 1,
                instance: 1,
                window: 1,
                element: slot as u64,
            },
            region: Region {
                display: 0,
                bounds: DirtyRect {
                    left,
                    top: 0,
                    right: left + 100,
                    bottom: 35,
                },
            },
            scale_milli: 1000,
            content: 0,
            layout: 0,
        },
    }
}

fn analyze(target: Target) -> GuiElementType {
    if target.content.is_multiple_of(2) {
        GuiElementType::TextInput
    } else {
        GuiElementType::Button
    }
}

#[derive(Default)]
struct Score {
    background: u64,
    foreground: u64,
    stale: u64,
    denied: u64,
    waits: Vec<u64>,
}
impl Score {
    fn request(&mut self, hit: bool, wrong: bool) {
        self.stale += u64::from(wrong);
        self.foreground += u64::from(!hit);
        self.waits.push(CHECK_MS + if hit { 0 } else { INSPECT_MS });
    }
    fn show(&mut self, name: &str) {
        self.waits.sort_unstable();
        let total = self.waits.len();
        let mean = self.waits.iter().sum::<u64>() as f64 / total.max(1) as f64;
        let p95 = self
            .waits
            .get((total * 95).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or_default();
        println!(
            "{name}: allowed={total} held={} fg={} bg={} stale={} mean_ms={mean:.2} p95_ms={p95}",
            self.denied, self.foreground, self.background, self.stale
        );
    }
}

fn replay(interval: Option<usize>) -> Result<(), &'static str> {
    let mut live: [Observation; N] = std::array::from_fn(field);
    let mut full: [Option<Target>; N] = [None; N];
    let mut signals: [Option<Target>; N] = [None; N];
    let mut selective = Refresh::default();
    let [mut cold, mut eager, mut blind, mut checked] = std::array::from_fn(|_| Score::default());
    let mut sequence = 0;
    for step in 0..360usize {
        let now = step as u64 * 200;
        let changed = (step / 6) % N;
        let blocked = step % 37 == 36;
        let requested = interval.is_some_and(|gap| step.is_multiple_of(gap));
        selective.set_scope((!blocked).then_some(SCOPE));
        if blocked {
            full.fill(None);
            signals.fill(None);
            if requested {
                for score in [&mut cold, &mut eager, &mut blind, &mut checked] {
                    score.denied += 1;
                }
                assert_eq!(selective.lookup(now, live[changed], || None), Lookup::Hold);
            }
            continue;
        }
        // Each tick includes a value change. Some arrive in a burst, and
        // some do not have a notification. Observers see the same input.
        let target = &mut live[changed].target;
        target.content += 1;
        let area = target.region.bounds;
        if step % 5 != 2 {
            for offset in 0..6 {
                sequence += 1;
                selective.notify(
                    now + offset,
                    sequence,
                    Change::Damage {
                        display: 0,
                        rects: &[area],
                    },
                );
            }
            full = live.map(|x| Some(x.target));
            eager.background += N as u64;
            signals[changed] = None;
        }
        // Two possible idle slots per tick. Each slot can finish before
        // the next one. Workers receive live data only for the requested slot.
        for at in [now + 30, now + 110] {
            let next = selective.next(at, Some(40), |id| {
                live.iter().copied().find(|o| o.target.id == id)
            });
            if let Some(job) = next {
                checked.background += 1;
                let expected = live
                    .iter()
                    .copied()
                    .find(|o| o.target.id == job.identity())
                    .ok_or("the synthetic identity must be live")?;
                let report = job
                    .run(at, || Some(expected), |target, _| Some(analyze(target)))
                    .ok_or("a fresh synthetic observation must complete")?;
                assert!(selective.finish(at + INSPECT_MS, report, || Some(expected)));
            }
        }
        if !requested {
            continue;
        }
        let current = live[changed];
        cold.request(false, false);
        eager.request(full[changed] == Some(current.target), false);
        full[changed] = Some(current.target);
        let previous = signals[changed];
        blind.request(
            previous.is_some(),
            previous.is_some_and(|v| v != current.target),
        );
        if previous.is_none() {
            signals[changed] = Some(current.target)
        }
        match selective.lookup(now + 160, current, || Some(current)) {
            Lookup::Ready(role) => checked.request(true, role != analyze(current.target)),
            Lookup::Miss => checked.request(false, false),
            Lookup::Hold => return Err("live, authorized observation was denied"),
        }
    }
    assert_eq!(checked.stale, 0);
    assert_eq!(cold.waits.len(), checked.waits.len());
    if interval == Some(1) {
        assert!(blind.stale > 0);
        assert!(checked.foreground < cold.foreground);
    }
    assert!(checked.background < eager.background);
    if interval != Some(1) {
        assert_eq!(checked.background, 0)
    }
    println!("request interval: {interval:?}");
    cold.show("on demand");
    eager.show("full refresh");
    blind.show("notifications alone");
    checked.show("selective + live check");
    Ok(())
}

fn main() -> Result<(), &'static str> {
    println!("Assumed inspection {INSPECT_MS} ms, per-request overhead {CHECK_MS} ms");
    for interval in [None, Some(19), Some(1)] {
        replay(interval)?;
    }
    Ok(())
}
