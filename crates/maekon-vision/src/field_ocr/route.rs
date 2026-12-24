//! Choose from locally probed engines. Native confidence scores are not calibrated
//! across providers (including constant values for some backends).

use super::{Hold, Kind};
use maekon_core::ports::ocr_provider::OcrProvider;
use std::{sync::Arc, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script {
    Hangul,
    Latin,
    Code,
    Digits,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Cpu,
    Accelerator,
}

/// Point-in-time observations from installation and device probes. Only advertise
/// scripts actually supported together. Missing device support is never inferred.
pub struct Engine {
    pub provider: Arc<dyn OcrProvider>,
    pub scripts: Vec<Script>,
    pub device: Option<Device>,
    pub cold_start: Duration,
    pub runtime: Duration,
    pub ready: bool,
}

impl Engine {
    pub(super) fn in_process(&self) -> bool {
        !self.provider.is_external() && self.provider.egress_endpoint_urls().is_empty()
    }

    pub(super) fn cost(&self) -> Duration {
        if self.ready {
            self.runtime
        } else {
            self.runtime.saturating_add(self.cold_start)
        }
    }

    fn supports(&self, kind: Kind) -> bool {
        use Script::{Code, Digits, Hangul, Latin};
        let required: &[Script] = match kind {
            Kind::Korean => &[Hangul],
            Kind::English => &[Latin],
            Kind::Code => &[Code],
            Kind::Digits => &[Digits],
            Kind::Mixed => &[Hangul, Latin, Digits],
            Kind::Identifier | Kind::Amount => &[Latin, Digits],
        };
        self.device.is_some() && required.iter().all(|s| self.scripts.contains(s))
    }
}

pub(super) fn order(mut inventory: Vec<Engine>, kind: Kind) -> Result<Vec<Engine>, Hold> {
    if inventory.len() > 16 {
        return Err(Hold::Limit);
    }
    inventory.retain(|e| e.supports(kind) && e.in_process());
    inventory.sort_by_key(Engine::cost);
    let mut choices = inventory.into_iter();
    let first = choices.next().ok_or(Hold::Unsupported)?;
    let second = choices.find(|e| !Arc::ptr_eq(&first.provider, &e.provider));
    Ok(std::iter::once(first).chain(second).collect())
}

/// Advisory only. Supplies neither a payload nor a capability for network use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Review {
    Local,
    SmallLowEffort,
    StrongHighEffort,
}

#[must_use]
pub fn review(kind: Kind, unresolved: bool, sensitive: bool, allowed: bool) -> Review {
    if !allowed || sensitive || !unresolved {
        return Review::Local;
    }
    match kind {
        Kind::Korean | Kind::English => Review::SmallLowEffort,
        Kind::Mixed | Kind::Code | Kind::Identifier | Kind::Digits | Kind::Amount => {
            Review::StrongHighEffort
        }
    }
}
