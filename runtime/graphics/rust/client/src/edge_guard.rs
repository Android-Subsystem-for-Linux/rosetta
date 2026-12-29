//! Deferral of touches that begin inside Android system-gesture zones.
//!
//! In immersive mode Android still owns edge swipes (home/recents from the bottom, back from the
//! sides, transient bars from the top) and may either deliver the whole swipe to the window or
//! pilfer it midway with `ACTION_CANCEL`. Forwarding those touches immediately makes the guest act
//! on a gesture the user aimed at Android. A touch that starts inside a zone is therefore held
//! until its intent is clear: a tap (lift before slop) or a drag along the edge / long hold is
//! replayed to the guest unchanged, while an inward swipe or a system `ACTION_CANCEL` never reaches
//! the guest at all. Touches that start outside every zone pass through untouched.

use crate::gesture::Viewport;
use crate::types::{
    EdgeInsets, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE, MOTION_ACTION_UP,
    MotionSample, TouchPoint,
};

/// Movement that commits a pending edge touch, matching Android's default touch slop.
const EDGE_SLOP_DP: f32 = 8.0;
/// A stationary hold longer than this is a press-and-hold aimed at the guest.
pub const EDGE_HOLD_MS: i64 = 300;
/// Bounds the replay buffer; a touch that keeps reporting sub-slop moves this long is released.
const MAX_BUFFERED_SAMPLES: usize = 64;

/// Owned copy of a [`MotionSample`] kept while an edge touch or palm-cooldown touch is undecided.
#[derive(Clone, Debug, PartialEq)]
pub struct HeldSample {
    pub action: i32,
    pub action_index: usize,
    pub time_ms: i64,
    pub points: Vec<TouchPoint>,
    pub canceled: bool,
}

impl HeldSample {
    pub fn from_sample(sample: &MotionSample<'_>) -> Self {
        Self {
            action: sample.action,
            action_index: sample.action_index,
            time_ms: sample.time_ms,
            points: sample.points.to_vec(),
            canceled: sample.canceled,
        }
    }

    pub fn as_sample(&self) -> MotionSample<'_> {
        MotionSample {
            action: self.action,
            action_index: self.action_index,
            time_ms: self.time_ms,
            points: &self.points,
            canceled: self.canceled,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Top,
    Bottom,
    Left,
    Right,
}

impl Edge {
    /// Splits a displacement into `(inward, along)` components relative to this edge.
    fn components(self, dx: f32, dy: f32) -> (f32, f32) {
        match self {
            Self::Top => (dy, dx.abs()),
            Self::Bottom => (-dy, dx.abs()),
            Self::Left => (dx, dy.abs()),
            Self::Right => (-dx, dy.abs()),
        }
    }
}

enum State {
    Idle,
    Pending {
        edges: Vec<Edge>,
        origin: TouchPoint,
        buffered: Vec<HeldSample>,
    },
    /// The system claimed the gesture; drop everything until the last finger lifts.
    Swallowing,
}

/// Outcome of routing one touch sample through the guard.
#[derive(Debug, PartialEq)]
pub enum EdgeVerdict {
    /// Deliver this sample to the touch engines as usual.
    Forward,
    /// The guard kept or discarded the sample; deliver nothing.
    Held,
    /// Deliver these samples in order (they include the current one).
    Release(Vec<HeldSample>),
}

pub struct EdgeGuard {
    zones: EdgeInsets,
    state: State,
}

impl Default for EdgeGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl EdgeGuard {
    pub fn new() -> Self {
        Self {
            zones: EdgeInsets::default(),
            state: State::Idle,
        }
    }

    /// Replaces the guarded zones; an in-flight decision keeps the zones it started with.
    pub fn set_zones(&mut self, zones: EdgeInsets) {
        self.zones = zones;
    }

    /// Drops any held or swallowed touch without delivering it.
    pub fn reset(&mut self) {
        self.state = State::Idle;
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        match &self.state {
            State::Pending { buffered, .. } => buffered.first().map(|s| s.time_ms + EDGE_HOLD_MS),
            State::Idle | State::Swallowing => None,
        }
    }

    /// Releases a pending touch held past [`EDGE_HOLD_MS`].
    pub fn on_timer(&mut self, now_ms: i64) -> Option<Vec<HeldSample>> {
        let expired = self
            .next_deadline_ms()
            .is_some_and(|deadline| now_ms >= deadline);
        expired.then(|| self.take_buffered())
    }

    pub fn filter(&mut self, sample: MotionSample<'_>, viewport: &Viewport) -> EdgeVerdict {
        match &mut self.state {
            State::Idle => self.filter_idle(sample, viewport),
            State::Swallowing => {
                if matches!(sample.action, MOTION_ACTION_UP | MOTION_ACTION_CANCEL) {
                    self.state = State::Idle;
                }
                EdgeVerdict::Held
            }
            State::Pending {
                edges,
                origin,
                buffered,
            } => match sample.action {
                MOTION_ACTION_CANCEL => {
                    self.state = State::Idle;
                    EdgeVerdict::Held
                }
                MOTION_ACTION_UP if sample.canceled => {
                    self.state = State::Idle;
                    EdgeVerdict::Held
                }
                MOTION_ACTION_MOVE => {
                    buffered.push(HeldSample::from_sample(&sample));
                    let Some(p) = sample.points.iter().find(|p| p.id == origin.id) else {
                        return EdgeVerdict::Release(self.take_buffered());
                    };
                    let (dx, dy) = (p.x - origin.x, p.y - origin.y);
                    let slop = EDGE_SLOP_DP * viewport.px_per_dp();
                    let inward_swipe = edges.iter().any(|edge| {
                        let (inward, along) = edge.components(dx, dy);
                        inward >= slop && inward >= along
                    });
                    if inward_swipe {
                        self.state = State::Swallowing;
                        EdgeVerdict::Held
                    } else if dx.hypot(dy) >= slop || buffered.len() >= MAX_BUFFERED_SAMPLES {
                        EdgeVerdict::Release(self.take_buffered())
                    } else {
                        EdgeVerdict::Held
                    }
                }
                _ => {
                    buffered.push(HeldSample::from_sample(&sample));
                    EdgeVerdict::Release(self.take_buffered())
                }
            },
        }
    }

    fn filter_idle(&mut self, sample: MotionSample<'_>, viewport: &Viewport) -> EdgeVerdict {
        if sample.action != MOTION_ACTION_DOWN || sample.points.len() != 1 {
            return EdgeVerdict::Forward;
        }
        let origin = sample.points[0];
        let edges = self.edges_at(origin, viewport);
        if edges.is_empty() {
            return EdgeVerdict::Forward;
        }
        self.state = State::Pending {
            edges,
            origin,
            buffered: vec![HeldSample::from_sample(&sample)],
        };
        EdgeVerdict::Held
    }

    fn edges_at(&self, p: TouchPoint, viewport: &Viewport) -> Vec<Edge> {
        let z = self.zones;
        let (w, h) = (viewport.width as f32, viewport.height as f32);
        [
            (Edge::Top, z.top > 0 && p.y < z.top as f32),
            (Edge::Bottom, z.bottom > 0 && p.y >= h - z.bottom as f32),
            (Edge::Left, z.left > 0 && p.x < z.left as f32),
            (Edge::Right, z.right > 0 && p.x >= w - z.right as f32),
        ]
        .into_iter()
        .filter_map(|(edge, inside)| inside.then_some(edge))
        .collect()
    }

    fn take_buffered(&mut self) -> Vec<HeldSample> {
        match std::mem::replace(&mut self.state, State::Idle) {
            State::Pending { buffered, .. } => buffered,
            State::Idle | State::Swallowing => Vec::new(),
        }
    }
}
