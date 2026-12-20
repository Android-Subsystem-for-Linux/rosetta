//! Output device session policies: retry backoff, Exclusive MMAP format cache and preemption
//! cooldown, and hardware latency outlier filtering.

use std::time::{Duration, Instant};

pub(crate) const INITIAL_RETRY_DELAY: Duration = Duration::from_millis(50);
pub(crate) const MAX_RETRY_DELAY: Duration = Duration::from_secs(2);
pub(crate) const EXCLUSIVE_DISCONNECT_WINDOW: Duration = Duration::from_secs(5);
pub(crate) const EXCLUSIVE_COOLDOWN: Duration = Duration::from_secs(10);
pub(crate) const MAX_HW_LATENCY_MS: f64 = 500.0;
const MAX_FORMAT_HINTS: usize = 16;

/// Rejects negative, NaN, sub-period, and runaway AAudio startup latency estimates.
pub(crate) fn filter_hardware_latency(ms: f64, period: Duration) -> Option<Duration> {
    let period_ms = period.as_secs_f64() * 1000.0;
    if !(period_ms..=MAX_HW_LATENCY_MS).contains(&ms) {
        return None;
    }
    Duration::try_from_secs_f64(ms / 1000.0).ok()
}

#[derive(Default)]
pub(crate) struct RetryBackoff {
    next_at: Option<Instant>,
    attempts: u32,
}

impl RetryBackoff {
    pub(crate) fn reset(&mut self) {
        self.next_at = None;
        self.attempts = 0;
    }

    pub(crate) fn clear_deadline(&mut self) {
        self.next_at = None;
    }

    pub(crate) fn remaining(&self, now: Instant) -> Option<Duration> {
        self.next_at
            .and_then(|at| at.checked_duration_since(now))
            .filter(|delay| !delay.is_zero())
    }

    pub(crate) fn schedule(&mut self, now: Instant) -> (Duration, bool) {
        let first_failure = self.attempts == 0;
        let shift = self.attempts.min(6);
        let delay = INITIAL_RETRY_DELAY
            .saturating_mul(1u32 << shift)
            .min(MAX_RETRY_DELAY);
        self.attempts = self.attempts.saturating_add(1);
        self.next_at = Some(now + delay);
        (delay, first_failure)
    }
}

/// Cached per-route sample format preference for AAudio MMAP Exclusive opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExclusiveFormatHint {
    Float,
    I16,
}

/// Per-route Exclusive format cache and preemption anti-thrash cooldown.
///
/// Two exclusive disconnects on the same `device_id` within `EXCLUSIVE_DISCONNECT_WINDOW` enter a
/// `EXCLUSIVE_COOLDOWN` Shared window; switching to a different route (`device_id`) immediately
/// clears the counter and cooldown.
#[derive(Default)]
pub(crate) struct ExclusivePolicy {
    format_hints: Vec<(i32, ExclusiveFormatHint)>,
    last_device_id: Option<i32>,
    last_disconnect: Option<(i32, Instant)>,
    cooldown: Option<(i32, Instant)>,
}

impl ExclusivePolicy {
    pub(crate) fn prefer_exclusive(&self, now: Instant) -> bool {
        self.cooldown.is_none_or(|(_, until)| now >= until)
    }

    pub(crate) fn preferred_initial_format(&self, prefer_exclusive: bool) -> ExclusiveFormatHint {
        if prefer_exclusive
            && let Some(device_id) = self.last_device_id
            && self.format_hint(device_id) == Some(ExclusiveFormatHint::I16)
        {
            return ExclusiveFormatHint::I16;
        }
        ExclusiveFormatHint::Float
    }

    pub(crate) fn format_hint(&self, device_id: i32) -> Option<ExclusiveFormatHint> {
        if device_id <= 0 {
            return None;
        }
        self.format_hints
            .iter()
            .find_map(|&(id, hint)| (id == device_id).then_some(hint))
    }

    pub(crate) fn record_format_hint(&mut self, device_id: i32, hint: ExclusiveFormatHint) {
        if device_id <= 0 {
            return;
        }
        if let Some((_, existing)) = self
            .format_hints
            .iter_mut()
            .find(|(id, _)| *id == device_id)
        {
            *existing = hint;
            return;
        }
        if self.format_hints.len() >= MAX_FORMAT_HINTS {
            self.format_hints.remove(0);
        }
        self.format_hints.push((device_id, hint));
    }

    pub(crate) fn on_opened(&mut self, device_id: i32) {
        if device_id > 0 {
            self.last_device_id = Some(device_id);
        }
        if let Some((prev_id, _)) = self.last_disconnect
            && prev_id != device_id
        {
            self.last_disconnect = None;
        }
        if let Some((cool_id, _)) = self.cooldown
            && cool_id != device_id
        {
            self.cooldown = None;
        }
    }

    pub(crate) fn on_disconnect(&mut self, now: Instant, device_id: i32, was_exclusive: bool) {
        if !was_exclusive {
            return;
        }
        if let Some((prev_id, prev_at)) = self.last_disconnect
            && prev_id == device_id
            && now.duration_since(prev_at) <= EXCLUSIVE_DISCONNECT_WINDOW
        {
            self.cooldown = Some((device_id, now + EXCLUSIVE_COOLDOWN));
            self.last_disconnect = None;
        } else {
            self.last_disconnect = Some((device_id, now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_backoff_grows_exponentially_caps_at_two_seconds_and_resets() {
        let mut backoff = RetryBackoff::default();
        let now = Instant::now();
        let expected_ms = [50, 100, 200, 400, 800, 1600, 2000, 2000, 2000];
        for (idx, ms) in expected_ms.into_iter().enumerate() {
            let (delay, first_failure) = backoff.schedule(now);
            assert_eq!(delay, Duration::from_millis(ms));
            assert_eq!(first_failure, idx == 0);
            assert_eq!(backoff.remaining(now), Some(delay));
            assert_eq!(backoff.remaining(now + delay), None);
        }

        backoff.clear_deadline();
        assert_eq!(backoff.remaining(now), None);

        backoff.reset();
        assert_eq!(backoff.remaining(now), None);
        let (delay, first_failure) = backoff.schedule(now);
        assert_eq!(delay, INITIAL_RETRY_DELAY);
        assert!(first_failure);
    }

    #[test]
    fn exclusive_policy_cooldown_and_per_device_format_hints() {
        let mut policy = ExclusivePolicy::default();
        let t0 = Instant::now();
        assert!(policy.prefer_exclusive(t0));
        assert_eq!(
            policy.preferred_initial_format(true),
            ExclusiveFormatHint::Float
        );

        // Cache I16 for speaker (device 3) and Float for USB DAC (device 7); ignore <= 0.
        policy.record_format_hint(0, ExclusiveFormatHint::I16);
        assert_eq!(policy.format_hint(0), None);
        policy.record_format_hint(3, ExclusiveFormatHint::I16);
        policy.record_format_hint(7, ExclusiveFormatHint::Float);
        policy.on_opened(3);
        assert_eq!(
            policy.preferred_initial_format(true),
            ExclusiveFormatHint::I16
        );
        assert_eq!(
            policy.preferred_initial_format(false),
            ExclusiveFormatHint::Float
        );

        // Single disconnect or disconnects > 5 s apart do not trigger cooldown.
        policy.on_disconnect(t0, 3, true);
        assert!(policy.prefer_exclusive(t0));
        policy.on_disconnect(t0 + Duration::from_secs(6), 3, true);
        assert!(policy.prefer_exclusive(t0 + Duration::from_secs(6)));

        // Second disconnect within 5 s on same device enters 10 s cooldown.
        policy.on_disconnect(t0 + Duration::from_secs(9), 3, true);
        assert!(!policy.prefer_exclusive(t0 + Duration::from_secs(9)));
        assert!(!policy.prefer_exclusive(t0 + Duration::from_secs(18)));
        assert!(policy.prefer_exclusive(t0 + Duration::from_secs(19)));

        // Route change to device 7 clears cooldown immediately.
        policy.on_disconnect(t0 + Duration::from_secs(20), 3, true);
        policy.on_disconnect(t0 + Duration::from_secs(21), 3, true);
        assert!(!policy.prefer_exclusive(t0 + Duration::from_secs(21)));
        policy.on_opened(7);
        assert!(policy.prefer_exclusive(t0 + Duration::from_secs(21)));
        assert_eq!(
            policy.preferred_initial_format(true),
            ExclusiveFormatHint::Float
        );

        // Non-exclusive disconnect never triggers cooldown.
        policy.on_disconnect(t0 + Duration::from_secs(22), 7, false);
        policy.on_disconnect(t0 + Duration::from_secs(23), 7, false);
        assert!(policy.prefer_exclusive(t0 + Duration::from_secs(23)));
    }

    #[test]
    fn filter_hardware_latency_rejects_outliers_and_accepts_in_range() {
        let period = Duration::from_millis(4);
        assert_eq!(filter_hardware_latency(f64::NAN, period), None);
        assert_eq!(filter_hardware_latency(-5.0, period), None);
        assert_eq!(filter_hardware_latency(3.9, period), None);
        assert_eq!(filter_hardware_latency(500.1, period), None);
        assert_eq!(filter_hardware_latency(f64::INFINITY, period), None);
        assert_eq!(
            filter_hardware_latency(4.0, period),
            Some(Duration::from_millis(4))
        );
        assert_eq!(
            filter_hardware_latency(12.5, period),
            Some(Duration::from_micros(12_500))
        );
        assert_eq!(
            filter_hardware_latency(500.0, period),
            Some(Duration::from_millis(500))
        );
    }
}
