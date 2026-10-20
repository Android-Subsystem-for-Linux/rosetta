//! 采样档位、滞回、显著变化和退避；不解释映射资源的缓存预算。

use super::{Duration, PressureMonitor};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Band {
    Normal,
    Tight,
    Critical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub(super) soft_limit: u32,
    pub(super) open_count: u32,
}

impl Snapshot {
    fn free(self) -> u32 {
        self.soft_limit.saturating_sub(self.open_count)
    }
}

impl PressureMonitor {
    pub(super) fn classify(previous: Band, current: Snapshot) -> Band {
        let free = current.free();
        if free <= Self::RESERVE || (previous == Band::Critical && free < Self::RESERVE * 2) {
            Band::Critical
        } else if free <= (current.soft_limit / 8).max(Self::RESERVE * 2)
            || (previous != Band::Normal && free < (current.soft_limit / 4).max(Self::RESERVE * 4))
        {
            Band::Tight
        } else {
            Band::Normal
        }
    }

    pub(super) fn significant(
        previous: Snapshot,
        current: Snapshot,
        old_band: Band,
        band: Band,
    ) -> bool {
        let old_free = previous.free();
        let free = current.free();
        previous.soft_limit != current.soft_limit
            || band != old_band
            || (band == Band::Critical && free < old_free)
            || free.abs_diff(old_free) >= (old_free / 8).max(Self::RESERVE / 4)
    }

    pub(super) fn next_interval(band: Band, activity: bool, previous: Duration) -> Duration {
        match band {
            Band::Critical => Self::MERGE,
            Band::Tight => Self::ACTIVE,
            Band::Normal if activity => Self::ACTIVE,
            Band::Normal => (previous * 2).min(Self::MAX_IDLE),
        }
    }
}
