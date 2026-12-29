use super::Harness;
use crate::evdev::{ABS_MAX, ABS_Y, DEV_TOUCH};
use crate::types::{
    CursorSpan, DisplayInputEvent, ImeViewport, MOTION_ACTION_DOWN, MOTION_ACTION_UP, TouchMode,
};

fn ime_input(
    occluded_bottom_px: i32,
    has_cursor_rect: bool,
    cursor_top: f32,
    cursor_bottom: f32,
    insets_reserved: bool,
) -> ImeViewport {
    ImeViewport {
        occluded_bottom_px,
        cursor: has_cursor_rect.then_some(CursorSpan {
            top: cursor_top,
            bottom: cursor_bottom,
        }),
        insets_reserved,
    }
}

#[test]
fn ime_pan_lifts_bottom_cursor_and_keeps_touch_coordinates_aligned() {
    let mut h = Harness::new(TouchMode::Multitouch);

    // Cursor in upper half (y=0.20..0.22) is unobstructed by an 800px bottom IME band on 2000px view.
    h.engine
        .update_ime_viewport(ime_input(800, true, 0.20, 0.22, false), &mut h.ui);
    assert!(h.ui.ui.is_empty());
    assert_eq!(h.engine.viewport().effective_pan_y(), 0.0);

    // Cursor near bottom (y=0.88..0.90 -> 1760..1800px, expanded to 24dp=48px min line -> bottom=1808px)
    // is occluded by 800px band (visible bottom=1200px).
    // With 24dp (48px at density 2.0) bottom margin: overflow = (1808 + 48) - 1200 = 656px -> pan_y = 0.328.
    h.engine
        .update_ime_viewport(ime_input(800, true, 0.88, 0.90, false), &mut h.ui);
    let pan_y = match h.ui.ui.last() {
        Some(DisplayInputEvent::ViewportChanged { zoom, pan_x, pan_y }) => {
            assert_eq!(*zoom, 1.0);
            assert_eq!(*pan_x, 0.0);
            *pan_y
        }
        other => panic!("expected ViewportChanged, got {other:?}"),
    };
    assert!((pan_y - 0.328).abs() < 1e-3, "unexpected pan_y={pan_y}");

    // Tapping screen_y=1144 (where cursor_bottom=1800px was shifted to: 1800 - 656) must map back to
    // guest norm_y ~= 0.90.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 100, &[(500.0, 1144.0)], 0);
    let mapped_y = h
        .pkts
        .evdev
        .iter()
        .find(|e| e.dev_idx == DEV_TOUCH && e.code == ABS_Y)
        .expect("ABS_Y event")
        .value;
    let expected_y = (0.90 * ABS_MAX as f32).round() as i32;
    assert!(
        (mapped_y - expected_y).abs() <= 2,
        "mapped_y={mapped_y} expected~={expected_y}"
    );

    // Dismissing the soft keyboard restores viewport back to 0.0.
    h.ui.clear();
    h.engine
        .update_ime_viewport(ime_input(0, true, 0.88, 0.90, false), &mut h.ui);
    assert_eq!(h.engine.viewport().effective_pan_y(), 0.0);
    assert!(matches!(
        h.ui.ui.last(),
        Some(DisplayInputEvent::ViewportChanged {
            zoom,
            pan_x,
            pan_y,
        }) if (*zoom - 1.0).abs() < 1e-5 && pan_x.abs() < 1e-5 && pan_y.abs() < 1e-5
    ));
}

#[test]
fn ime_pan_clamps_to_occluded_height_and_uses_last_touch_fallback() {
    let mut h = Harness::new(TouchMode::Multitouch);

    // Tap near the very bottom (y=1960/2000 = 0.98), then open keyboard without guest cursor rect.
    h.frame(MOTION_ACTION_DOWN, 50, &[(500.0, 1960.0)], 0);
    h.frame(MOTION_ACTION_UP, 80, &[(500.0, 1960.0)], 0);
    h.ui.clear();

    h.engine
        .update_ime_viewport(ime_input(700, false, 0.0, 0.0, false), &mut h.ui);
    // Max shift is clamped to occluded_frac = 700/2000 = 0.35 so desktop bottom sits flush above IME.
    let eff = h.engine.viewport().effective_pan_y();
    assert!(
        (eff - 0.35).abs() < 1e-3,
        "expected clamped 0.35, got {eff}"
    );

    // When the guest compositor reserves IME insets natively (e.g. Phosh layer-shell exclusive zone),
    // host panning yields back to 0.0 for both fallback and stale Xwayland/XIM rects to avoid
    // double-shifting shrunk windows.
    h.engine
        .update_ime_viewport(ime_input(700, false, 0.0, 0.0, true), &mut h.ui);
    assert_eq!(h.engine.viewport().effective_pan_y(), 0.0);
    h.engine
        .update_ime_viewport(ime_input(700, true, 0.90, 0.93, true), &mut h.ui);
    assert_eq!(h.engine.viewport().effective_pan_y(), 0.0);

    // Closing keyboard clears fallback anchor and restores viewport.
    h.engine
        .update_ime_viewport(ime_input(0, false, 0.0, 0.0, false), &mut h.ui);
    assert_eq!(h.engine.viewport().effective_pan_y(), 0.0);
}

#[test]
fn ime_pan_works_while_zoomed_and_restores_user_pan_on_dismiss() {
    let mut h = Harness::new(TouchMode::TouchPointer);
    // Zoom to 2.0x centered -> pan_y = 0.25 (visible guest y: 0.25..0.75).
    h.engine.set_viewport_zoom(2.0, &mut h.ui);
    let base_pan_y = h.engine.viewport().pan_y;
    assert!((base_pan_y - 0.25).abs() < 1e-4);

    // Cursor at guest y=0.68..0.70 -> screen_bottom = (0.70 - 0.25) * 2.0 * 2000 = 1800px.
    // With 800px keyboard (visible bottom=1200px), viewport shifts further down into guest content.
    h.engine
        .update_ime_viewport(ime_input(800, true, 0.68, 0.70, false), &mut h.ui);
    assert!(h.engine.viewport().effective_pan_y() > base_pan_y + 0.10);

    // Dismissing keyboard returns cleanly to user's base_pan_y (0.25) at zoom 2.0x.
    h.engine
        .update_ime_viewport(ime_input(0, true, 0.68, 0.70, false), &mut h.ui);
    assert_eq!(h.engine.viewport().zoom, 2.0);
    assert!((h.engine.viewport().effective_pan_y() - base_pan_y).abs() < 1e-4);
}

#[test]
fn ime_pan_survives_orientation_reset_in_cramped_landscape() {
    let mut h = Harness::new(TouchMode::Multitouch);
    // Simulate rotation where Compose delivers landscape insets (940/1080 = 87%) + bottom cursor
    // BEFORE SurfaceView.surfaceChanged updates view metrics and resets user viewport.
    h.engine
        .update_ime_viewport(ime_input(940, true, 0.955, 0.958, false), &mut h.ui);
    h.ui.clear();

    h.engine
        .set_view_metrics(2400, 1080, 2.75, 440.0, 440.0, &mut h.ui);
    h.engine.reset_viewport(&mut h.ui);

    // Must re-evaluate against the new 1080px height and lift ~0.87 so the cursor stays above the
    // 940px landscape keyboard + extra-keys bar.
    let eff = h.engine.viewport().effective_pan_y();
    assert!(
        (eff - 940.0 / 1080.0).abs() < 0.01,
        "expected ~0.87, got {eff}"
    );
    assert!(matches!(
        h.ui.ui.last(),
        Some(DisplayInputEvent::ViewportChanged { zoom, pan_x, pan_y })
            if (*zoom - 1.0).abs() < 1e-5 && pan_x.abs() < 1e-5 && (*pan_y - eff).abs() < 1e-5
    ));

    // Exiting a display session must clear cached IME input so the next container session cannot
    // inherit a stale lift after `reset_viewport()`.
    h.engine.reset_session_viewport(&mut h.ui);
    assert_eq!(h.engine.viewport().effective_pan_y(), 0.0);
    h.engine.reset_viewport(&mut h.ui);
    assert_eq!(h.engine.viewport().effective_pan_y(), 0.0);
}

#[test]
fn set_viewport_zoom_to_1x_preserves_active_ime_lift() {
    let mut h = Harness::new(TouchMode::TouchPointer);
    h.engine
        .update_ime_viewport(ime_input(800, true, 0.88, 0.90, false), &mut h.ui);
    let lifted_pan_y = h.engine.viewport().effective_pan_y();
    assert!(lifted_pan_y > 0.30, "expected IME lift, got {lifted_pan_y}");

    // Zooming in absorbs manual pan, then zooming back out to 1.0x must restore the active IME
    // lift instead of dropping the cursor back behind the keyboard.
    h.engine.set_viewport_zoom(2.0, &mut h.ui);
    assert_eq!(h.engine.viewport().zoom, 2.0);
    h.ui.clear();

    h.engine.set_viewport_zoom(1.0, &mut h.ui);
    assert_eq!(h.engine.viewport().zoom, 1.0);
    assert!(
        (h.engine.viewport().effective_pan_y() - lifted_pan_y).abs() < 1e-3,
        "set_viewport_zoom(1.0) dropped IME lift: got {} expected {}",
        h.engine.viewport().effective_pan_y(),
        lifted_pan_y
    );
}
