//! Stylus palm rejection with 300 ms post-lift cooldown and immediate 2-finger breakout.
//!
//! While the stylus is actively hovering or touching, all finger contacts are dropped (and any
//! pre-existing fingers + `EdgeGuard` state are canceled by `InputEngine`). After the stylus lifts
//! or exits proximity, a 300 ms cooldown buffers a single finger (discarded if lifted before expiry
//! to block resting-palm taps) while immediately replaying `[finger 1 DOWN, ..., finger 2
//! POINTER_DOWN]` the instant a second finger touches down (2-finger canvas pan/pinch breakout).

use crate::edge_guard::HeldSample;
use crate::types::{
    MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN,
    MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionSample,
};

/// Post-lift cooldown window during which a lone finger is buffered against stray palm contact.
pub const PALM_COOLDOWN_MS: i64 = 300;
const MAX_BUFFERED_PALM_SAMPLES: usize = 64;

/// Routing verdict returned by `StylusPalmGuard::filter`.
#[derive(Debug, PartialEq)]
pub enum PalmVerdict {
    Forward,
    Held,
    Release(Vec<HeldSample>),
}

enum PalmState {
    Idle,
    StylusActive,
    Cooldown {
        deadline_ms: i64,
        buffered: Vec<HeldSample>,
    },
}

pub struct StylusPalmGuard {
    state: PalmState,
}

impl Default for StylusPalmGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl StylusPalmGuard {
    pub fn new() -> Self {
        Self {
            state: PalmState::Idle,
        }
    }

    /// Marks the stylus as actively hovering or touching, dropping any buffered cooldown contact.
    pub fn on_stylus_active(&mut self) {
        self.state = PalmState::StylusActive;
    }

    /// Enters (or refreshes) the 300 ms post-lift cooldown window.
    pub fn on_stylus_inactive(&mut self, now_ms: i64) {
        self.state = PalmState::Cooldown {
            deadline_ms: now_ms.saturating_add(PALM_COOLDOWN_MS),
            buffered: Vec::new(),
        };
    }

    /// Clears active palm-guard state and any cooldown timer.
    pub fn reset(&mut self) {
        self.state = PalmState::Idle;
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        match &self.state {
            PalmState::Cooldown { deadline_ms, .. } => Some(*deadline_ms),
            PalmState::Idle | PalmState::StylusActive => None,
        }
    }

    /// Expires the cooldown window and returns any lone finger that remained held past 300 ms.
    pub fn on_timer(&mut self, now_ms: i64) -> Option<Vec<HeldSample>> {
        let expired = self
            .next_deadline_ms()
            .is_some_and(|deadline| now_ms >= deadline);
        if !expired {
            return None;
        }
        match std::mem::replace(&mut self.state, PalmState::Idle) {
            PalmState::Cooldown { buffered, .. } if !buffered.is_empty() => Some(buffered),
            _ => None,
        }
    }

    pub fn filter(&mut self, sample: MotionSample<'_>) -> PalmVerdict {
        match &mut self.state {
            PalmState::Idle => PalmVerdict::Forward,
            PalmState::StylusActive => PalmVerdict::Held,
            PalmState::Cooldown {
                deadline_ms,
                buffered,
            } => {
                if sample.time_ms >= *deadline_ms {
                    let mut out = std::mem::take(buffered);
                    self.state = PalmState::Idle;
                    if out.is_empty() {
                        return PalmVerdict::Forward;
                    }
                    out.push(HeldSample::from_sample(&sample));
                    return PalmVerdict::Release(out);
                }

                match sample.action {
                    MOTION_ACTION_DOWN => {
                        buffered.clear();
                        buffered.push(HeldSample::from_sample(&sample));
                        PalmVerdict::Held
                    }
                    MOTION_ACTION_POINTER_DOWN => {
                        let mut out = std::mem::take(buffered);
                        out.push(HeldSample::from_sample(&sample));
                        self.state = PalmState::Idle;
                        PalmVerdict::Release(out)
                    }
                    MOTION_ACTION_MOVE => {
                        if sample.points.len() >= 2 {
                            let mut out = std::mem::take(buffered);
                            out.push(HeldSample::from_sample(&sample));
                            self.state = PalmState::Idle;
                            return PalmVerdict::Release(out);
                        }
                        if !buffered.is_empty() {
                            if buffered.len() < MAX_BUFFERED_PALM_SAMPLES {
                                buffered.push(HeldSample::from_sample(&sample));
                            } else if let Some(last) = buffered.last_mut() {
                                // Preserve `buffered[0]` (`DOWN`) while keeping latest position.
                                *last = HeldSample::from_sample(&sample);
                            }
                        }
                        PalmVerdict::Held
                    }
                    MOTION_ACTION_UP | MOTION_ACTION_CANCEL => {
                        buffered.clear();
                        PalmVerdict::Held
                    }
                    MOTION_ACTION_POINTER_UP => PalmVerdict::Held,
                    _ => PalmVerdict::Held,
                }
            }
        }
    }
}
