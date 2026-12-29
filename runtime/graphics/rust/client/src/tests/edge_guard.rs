use super::Harness;
use crate::edge_guard::{EDGE_HOLD_MS, EdgeGuard, HeldSampleVerdict};
use crate::evdev::{ABS_MT_TOOL_TYPE, ABS_MT_TRACKING_ID, EV_ABS, MT_TOOL_PALM};
use crate::gesture::Viewport;
use crate::stylus::palm_guard::StylusPalmGuard;
use crate::types::{
    EdgeInsets, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE, MOTION_ACTION_UP,
    MotionSample, SurfaceEdges, TouchMode, TouchPoint,
};

/// 1000x2000 view at density 2.0: 16 px slop, 60 px bottom (home) and 40 px side (back) zones.
fn guarded() -> Harness {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_surface_edges(SurfaceEdges {
        cutout: EdgeInsets::default(),
        gestures: EdgeInsets {
            top: 0,
            bottom: 60,
            left: 40,
            right: 40,
        },
    });
    h
}

fn tracking_ids(h: &Harness) -> Vec<i32> {
    h.pkts
        .evdev
        .iter()
        .filter(|e| e.ev_type == EV_ABS && e.code == ABS_MT_TRACKING_ID)
        .map(|e| e.value)
        .collect()
}

#[test]
fn inward_swipe_from_gesture_zone_never_reaches_guest() {
    let mut h = guarded();
    h.frame(MOTION_ACTION_DOWN, 0, &[(500.0, 1990.0)], 0);
    h.frame(MOTION_ACTION_MOVE, 16, &[(502.0, 1960.0)], 0);
    h.frame(MOTION_ACTION_MOVE, 32, &[(504.0, 1700.0)], 0);
    h.frame(MOTION_ACTION_UP, 48, &[(504.0, 1700.0)], 0);
    assert!(h.pkts.evdev.is_empty());
}

#[test]
fn system_cancel_of_held_edge_touch_is_silent() {
    let mut h = guarded();
    h.frame(MOTION_ACTION_DOWN, 0, &[(10.0, 1000.0)], 0);
    h.frame(MOTION_ACTION_CANCEL, 20, &[(12.0, 1000.0)], 0);
    assert!(h.pkts.evdev.is_empty());
}

#[test]
fn tap_in_gesture_zone_is_replayed_on_lift() {
    let mut h = guarded();
    h.frame(MOTION_ACTION_DOWN, 0, &[(500.0, 1990.0)], 0);
    assert!(h.pkts.evdev.is_empty());
    h.frame(MOTION_ACTION_UP, 80, &[(501.0, 1990.0)], 0);
    let ids = tracking_ids(&h);
    assert_eq!(ids.len(), 2);
    assert!(ids[0] >= 0);
    assert_eq!(ids[1], -1);
}

#[test]
fn hold_or_drag_along_edge_releases_touch_to_guest() {
    let mut h = guarded();
    h.frame(MOTION_ACTION_DOWN, 0, &[(500.0, 1990.0)], 0);
    h.engine.on_timer(EDGE_HOLD_MS, &mut h.pkts, &mut h.ui);
    assert_eq!(tracking_ids(&h).len(), 1);
    h.frame(MOTION_ACTION_MOVE, EDGE_HOLD_MS + 16, &[(500.0, 1700.0)], 0);
    assert!(!h.pkts.evdev.is_empty());

    let mut h = guarded();
    h.frame(MOTION_ACTION_DOWN, 0, &[(500.0, 1990.0)], 0);
    h.frame(MOTION_ACTION_MOVE, 16, &[(560.0, 1988.0)], 0);
    assert_eq!(tracking_ids(&h).len(), 1);
}

#[test]
fn touches_outside_zones_pass_through_and_cancel_as_palm() {
    let mut h = guarded();
    h.frame(MOTION_ACTION_DOWN, 0, &[(500.0, 1000.0)], 0);
    assert_eq!(tracking_ids(&h).len(), 1);
    h.pkts.clear();
    h.frame(MOTION_ACTION_CANCEL, 16, &[(500.0, 1000.0)], 0);
    let palm = h
        .pkts
        .evdev
        .iter()
        .position(|e| e.code == ABS_MT_TOOL_TYPE && e.value == MT_TOOL_PALM);
    let release = h
        .pkts
        .evdev
        .iter()
        .position(|e| e.code == ABS_MT_TRACKING_ID && e.value == -1);
    assert!(palm.is_some() && palm < release);
}

#[test]
fn edge_guard_releases_at_64_samples_while_palm_guard_holds_and_overwrites_last() {
    fn mk(action: i32, time_ms: i64, points: &[TouchPoint]) -> MotionSample<'_> {
        MotionSample {
            action,
            action_index: 0,
            time_ms,
            points,
            canceled: false,
        }
    }
    let mut vp = Viewport::default();
    vp.set_metrics(1000, 2000, 2.0, 320.0, 320.0);

    let mut edge = EdgeGuard::new();
    edge.set_zones(EdgeInsets {
        bottom: 60,
        ..EdgeInsets::default()
    });
    let down = [TouchPoint {
        id: 0,
        x: 500.0,
        y: 1990.0,
    }];
    assert_eq!(
        edge.filter(mk(MOTION_ACTION_DOWN, 0, &down), &vp),
        HeldSampleVerdict::Held
    );
    let mut released_len = None;
    for i in 1..64 {
        let pt = [TouchPoint {
            id: 0,
            x: 500.0 + (i % 2) as f32,
            y: 1990.0,
        }];
        if let HeldSampleVerdict::Release(buf) = edge.filter(mk(MOTION_ACTION_MOVE, i, &pt), &vp) {
            released_len = Some(buf.len());
            break;
        }
    }
    assert_eq!(released_len, Some(64));

    let mut palm = StylusPalmGuard::new();
    palm.on_stylus_inactive(0);
    assert_eq!(
        palm.filter(mk(MOTION_ACTION_DOWN, 10, &down)),
        HeldSampleVerdict::Held
    );
    for i in 1..70 {
        let pt = [TouchPoint {
            id: 0,
            x: 500.0 + i as f32,
            y: 1000.0,
        }];
        assert_eq!(
            palm.filter(mk(MOTION_ACTION_MOVE, 10 + i, &pt)),
            HeldSampleVerdict::Held
        );
    }
    let released = palm.on_timer(300).expect("cooldown expiry releases buffer");
    assert_eq!(released.len(), 64);
    assert_eq!(released[0].action, MOTION_ACTION_DOWN);
    assert_eq!(released.last().unwrap().points[0].x, 569.0);
}
