use std::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use super::{DecodedGeometry, Harness};
use crate::engine::AKEYCODE_STYLUS_BUTTON_TAIL;
use crate::evdev::{
    ABS_DISTANCE, ABS_MAX, ABS_MT_TRACKING_ID, ABS_PRESSURE, ABS_TILT_X, ABS_X, ABS_Y, BTN_MIDDLE,
    BTN_STYLUS, BTN_STYLUS2, BTN_TOOL_PEN, BTN_TOOL_RUBBER, BTN_TOUCH, DEV_GRAPHICS_TABLET,
    DEV_KEYBOARD, DEV_REL_MOUSE, DEV_STYLUS, DEV_TOUCH, DISTANCE_MAX, EV_ABS, EV_KEY, EV_REL,
    EV_SYN, PRESSURE_MAX, REL_X, REL_Y, SYN_REPORT,
};
use crate::stylus::palm_guard::PALM_COOLDOWN_MS;
use crate::stylus::tablet::spherical_tilt_deg;
use crate::stylus::{PROXIMITY_OUT_DEBOUNCE_MS, normalize_stylus_action};
use crate::types::{
    BUTTON_STYLUS_PRIMARY, BUTTON_STYLUS_SECONDARY, DisplayInputEvent, EdgeInsets, InputDevice,
    KEY_ACTION_DOWN, KEY_ACTION_UP, MOTION_ACTION_BUTTON_PRESS, MOTION_ACTION_BUTTON_RELEASE,
    MOTION_ACTION_DOWN, MOTION_ACTION_HOVER_ENTER, MOTION_ACTION_HOVER_EXIT,
    MOTION_ACTION_HOVER_MOVE, MOTION_ACTION_MOVE, MOTION_ACTION_POINTER_DOWN,
    MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionAxis, StylusSample, StylusTool, SurfaceEdges,
    TabletConfig, TabletMode, TouchMode,
};

fn pen_sample(action: i32, time_ms: i64, x: f32, y: f32, pressure: f32) -> StylusSample {
    StylusSample {
        device_id: 7,
        action,
        time_ms,
        x,
        y,
        pressure,
        tilt: 0.0,
        orientation: 0.0,
        distance: 0.0,
        button_state: 0,
        tool: StylusTool::Pen,
        canceled: false,
    }
}

#[test]
fn spherical_tilt_and_left_handed_flip_math() {
    assert_eq!(spherical_tilt_deg(0.0, 0.0, false), (0, 0));
    assert_eq!(spherical_tilt_deg(f32::NAN, 0.0, false), (0, 0));
    assert_eq!(spherical_tilt_deg(FRAC_PI_4, FRAC_PI_2, false), (45, 0));
    assert_eq!(spherical_tilt_deg(FRAC_PI_4, 0.0, false), (0, -45));
    assert_eq!(spherical_tilt_deg(FRAC_PI_4, FRAC_PI_2, true), (-45, 0));
    assert_eq!(spherical_tilt_deg(FRAC_PI_4, 0.0, true), (0, 45));
}

#[test]
fn strict_two_frame_pen_eraser_switch_and_double_click() {
    let mut h = Harness::new(TouchMode::Multitouch);
    let mut hover = pen_sample(MOTION_ACTION_HOVER_ENTER, 100, 500.0, 1000.0, 0.0);
    hover.distance = 0.5;
    h.stylus(hover);
    assert_eq!(h.pkts.evdev_packets.len(), 1);
    assert!(
        h.pkts.evdev_packets[0]
            .iter()
            .any(|e| e.dev_idx == DEV_STYLUS && e.code == BTN_TOOL_PEN && e.value == 1)
    );

    // Hardware eraser switch MUST emit 2 distinct frames: [BTN_TOOL_PEN=0, SYN] then [BTN_TOOL_RUBBER=1, ABS_*, SYN].
    h.pkts.clear();
    let mut eraser = pen_sample(MOTION_ACTION_HOVER_MOVE, 116, 510.0, 1010.0, 0.0);
    eraser.tool = StylusTool::Eraser;
    h.stylus(eraser);
    assert_eq!(h.pkts.evdev_packets.len(), 2);
    assert_eq!(
        h.pkts.evdev_packets[0]
            .iter()
            .map(|e| (e.dev_idx, e.ev_type, e.code, e.value))
            .collect::<Vec<_>>(),
        vec![
            (DEV_STYLUS, EV_KEY, BTN_TOOL_PEN, 0),
            (DEV_STYLUS, EV_SYN, SYN_REPORT, 0),
        ]
    );
    let f2 = &h.pkts.evdev_packets[1];
    assert_eq!(
        (f2[0].dev_idx, f2[0].ev_type, f2[0].code, f2[0].value),
        (DEV_STYLUS, EV_KEY, BTN_TOOL_RUBBER, 1)
    );
    assert!(f2.iter().any(|e| e.ev_type == EV_ABS && e.code == ABS_X));

    // Stylus barrel double-click performs the exact same 2-frame switch in proximity.
    h.stylus(pen_sample(
        MOTION_ACTION_HOVER_MOVE,
        130,
        500.0,
        1000.0,
        0.0,
    ));
    h.pkts.clear();
    assert_eq!(
        h.engine.on_pencil_double_click(140, &mut h.pkts, &mut h.ui),
        StylusTool::Eraser
    );
    assert_eq!(h.pkts.evdev_packets.len(), 2);
    assert_eq!(
        (
            h.pkts.evdev_packets[0][0].code,
            h.pkts.evdev_packets[0][0].value
        ),
        (BTN_TOOL_PEN, 0)
    );
    assert_eq!(
        (
            h.pkts.evdev_packets[1][0].code,
            h.pkts.evdev_packets[1][0].value
        ),
        (BTN_TOOL_RUBBER, 1)
    );
}

#[test]
fn graphics_tablet_mapper_proportions_scale_and_left_hand_flip() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_external_display_size(1920, 1080, &mut h.ui);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.engine.set_tablet_config(
        TabletConfig {
            mode: TabletMode::Hybrid,
            force_proportions: true,
            area_scale: 0.5,
            left_handed: true,
        },
        100,
        &mut h.pkts,
        &mut h.ui,
    );

    let area = h.engine.tablet_active_area();
    assert!(area.active);
    assert!((area.left_px - 250.0).abs() < 1.0 && (area.right_px - 750.0).abs() < 1.0);
    assert!((area.top_px - 859.375).abs() < 1.0 && (area.bottom_px - 1140.625).abs() < 1.0);
    assert!(
        h.ui.ui.iter().any(
            |e| matches!(e, DisplayInputEvent::TabletActiveAreaChanged { area: a } if a.active)
        )
    );

    h.engine
        .register_motion_range(7, MotionAxis::Distance, 0.0, 20.0, 0.0);
    h.pkts.clear();
    let mut s = pen_sample(MOTION_ACTION_DOWN, 120, area.left_px, area.top_px, 0.5);
    s.tilt = FRAC_PI_4;
    s.orientation = FRAC_PI_2;
    h.stylus(s);
    assert!(
        h.pkts
            .evdev
            .iter()
            .all(|e| e.dev_idx == DEV_GRAPHICS_TABLET)
    );
    let find_val = |code| h.pkts.evdev.iter().find(|e| e.code == code).unwrap().value;
    assert_eq!((find_val(ABS_X), find_val(ABS_Y)), (ABS_MAX, ABS_MAX));
    assert!((find_val(ABS_PRESSURE) - (PRESSURE_MAX / 2)).abs() <= 1);
    assert_eq!(find_val(ABS_TILT_X), -45);

    h.pkts.clear();
    let mut hv = pen_sample(MOTION_ACTION_HOVER_MOVE, 140, 500.0, 1000.0, 0.0);
    hv.distance = 10.0;
    h.stylus(hv);
    let dist = h
        .pkts
        .evdev
        .iter()
        .find(|e| e.code == ABS_DISTANCE)
        .unwrap()
        .value;
    assert!((dist - (DISTANCE_MAX / 2)).abs() <= 1);
}

#[test]
fn graphics_tablet_pen_only_and_off_modes() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine
        .set_companion_mode(true, 100, &mut h.pkts, &mut h.ui);
    h.engine.set_tablet_config(
        TabletConfig {
            mode: TabletMode::PenOnly,
            force_proportions: true,
            area_scale: 1.0,
            left_handed: false,
        },
        200,
        &mut h.pkts,
        &mut h.ui,
    );
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 210, &[(500.0, 500.0)], 0);
    h.frame(MOTION_ACTION_UP, 240, &[(500.0, 500.0)], 0);
    assert!(h.pkts.evdev.is_empty());

    h.engine.set_tablet_config(
        TabletConfig {
            mode: TabletMode::Off,
            force_proportions: true,
            area_scale: 1.0,
            left_handed: false,
        },
        300,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(!h.engine.tablet_active_area().active);
    h.pkts.clear();
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 310, 500.0, 1000.0, 0.8));
    assert!(h.pkts.evdev.is_empty());
}

#[test]
fn stylus_bypasses_edge_guard_and_palm_guard_handles_cooldown_and_breakout() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine.set_surface_edges(SurfaceEdges {
        cutout: EdgeInsets::default(),
        gestures: EdgeInsets {
            top: 0,
            bottom: 80,
            left: 80,
            right: 80,
        },
    });

    h.frame(MOTION_ACTION_DOWN, 10, &[(500.0, 500.0)], 0);
    h.pkts.clear();
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 20, 500.0, 1990.0, 0.7));
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_TOUCH && e.code == ABS_MT_TRACKING_ID && e.value == -1)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_STYLUS && e.code == BTN_TOUCH && e.value == 1)
    );

    h.pkts.clear();
    h.stylus(pen_sample(MOTION_ACTION_UP, 100, 500.0, 1990.0, 0.0));
    assert_eq!(
        h.engine.next_deadline_ms(),
        Some(100 + PROXIMITY_OUT_DEBOUNCE_MS)
    );

    // Lone finger tap during 300 ms cooldown is buffered and dropped on lift.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 120, &[(400.0, 400.0)], 0);
    h.frame(MOTION_ACTION_UP, 150, &[(400.0, 400.0)], 0);
    assert!(h.pkts.evdev.is_empty());

    // 60 ms debounce fires proximity-out while 300 ms cooldown remains armed.
    h.engine
        .on_timer(100 + PROXIMITY_OUT_DEBOUNCE_MS, &mut h.pkts, &mut h.ui);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_STYLUS && e.code == BTN_TOOL_PEN && e.value == 0)
    );
    assert_eq!(h.engine.next_deadline_ms(), Some(100 + PALM_COOLDOWN_MS));

    // 2-finger breakout replays both finger 1 DOWN and finger 2 POINTER_DOWN immediately.
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 200, &[(300.0, 500.0)], 0);
    assert!(h.pkts.evdev.is_empty());
    h.frame(
        MOTION_ACTION_POINTER_DOWN,
        215,
        &[(300.0, 500.0), (600.0, 500.0)],
        1,
    );
    let new_id_count = h
        .pkts
        .evdev
        .iter()
        .filter(|e| e.dev_idx == DEV_TOUCH && e.code == ABS_MT_TRACKING_ID && e.value > 0)
        .count();
    assert_eq!(new_id_count, 2);
    assert_eq!(h.engine.next_deadline_ms(), None);
}

#[test]
fn palm_cooldown_replays_held_single_finger_after_300ms_and_hover_exit_debounces() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.stylus(pen_sample(
        MOTION_ACTION_HOVER_ENTER,
        100,
        400.0,
        400.0,
        0.0,
    ));
    h.pkts.clear();
    h.stylus(pen_sample(MOTION_ACTION_HOVER_EXIT, 110, 400.0, 400.0, 0.0));
    assert!(h.pkts.evdev.is_empty());
    assert_eq!(h.engine.next_deadline_ms(), Some(170));

    // Immediate ACTION_DOWN cancels debounce -> continuous proximity without tool flicker.
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 112, 400.0, 400.0, 0.6));
    assert!(!h.pkts.evdev.iter().any(|e| e.code == BTN_TOOL_PEN));

    // Lift at t=200 -> finger held across 300 ms cooldown replays on timer at t=500.
    h.stylus(pen_sample(MOTION_ACTION_UP, 200, 400.0, 400.0, 0.0));
    h.pkts.clear();
    h.frame(MOTION_ACTION_DOWN, 250, &[(300.0, 300.0)], 0);
    assert!(h.pkts.evdev.is_empty());
    h.engine
        .on_timer(200 + PALM_COOLDOWN_MS, &mut h.pkts, &mut h.ui);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_TOUCH && e.code == ABS_MT_TRACKING_ID && e.value > 0)
    );
}

#[test]
fn express_mmb_pen_drag_and_release_all_and_geometry_packet() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.engine
        .set_express_mmb_armed(true, 100, &mut h.pkts, &mut h.ui);
    assert!(h.engine.is_express_mmb_armed());

    h.pkts.clear();
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 110, 500.0, 500.0, 0.9));
    h.stylus(pen_sample(MOTION_ACTION_MOVE, 126, 560.0, 530.0, 0.9));
    h.stylus(pen_sample(MOTION_ACTION_UP, 140, 560.0, 530.0, 0.0));
    assert!(!h.pkts.evdev.iter().any(|e| e.code == BTN_TOUCH));
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_MIDDLE && e.value == 1)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_REL && e.code == REL_X)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.ev_type == EV_REL && e.code == REL_Y)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_MIDDLE && e.value == 0)
    );

    h.engine
        .set_express_mmb_armed(false, 200, &mut h.pkts, &mut h.ui);
    let mut down = pen_sample(MOTION_ACTION_DOWN, 210, 400.0, 600.0, 0.8);
    down.button_state = BUTTON_STYLUS_PRIMARY | BUTTON_STYLUS_SECONDARY;
    h.stylus(down);
    h.pkts.clear();
    h.engine.release_all(250, &mut h.pkts, &mut h.ui);
    for code in [BTN_TOUCH, BTN_STYLUS, BTN_STYLUS2, BTN_TOOL_PEN] {
        assert!(
            h.pkts
                .evdev
                .iter()
                .any(|e| e.dev_idx == DEV_STYLUS && e.code == code && e.value == 0)
        );
    }
    assert_eq!(h.engine.next_deadline_ms(), None);

    h.pkts.clear();
    h.engine
        .send_geometry(InputDevice::GraphicsTablet, 72, 128, &mut h.pkts);
    assert_eq!(
        h.pkts.geometry,
        vec![DecodedGeometry {
            target_dev_idx: DEV_GRAPHICS_TABLET,
            width_mm: 72,
            height_mm: 128,
        }]
    );
}

#[test]
fn barrel_button_and_combo_pointer_events_preserve_active_pen_stroke() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 100, 400.0, 600.0, 0.75));
    h.pkts.clear();

    // Pressing and releasing barrel button mid-stroke must NOT drop BTN_TOUCH or pressure.
    let mut btn_press = pen_sample(MOTION_ACTION_BUTTON_PRESS, 110, 405.0, 605.0, 0.0);
    btn_press.button_state = BUTTON_STYLUS_PRIMARY;
    h.stylus(btn_press);
    assert!(
        !h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_TOUCH && e.value == 0)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_STYLUS && e.value == 1)
    );
    let preserved_p = h
        .pkts
        .evdev
        .iter()
        .find(|e| e.code == ABS_PRESSURE)
        .unwrap()
        .value;
    assert!(preserved_p > 0, "expected preserved pressure > 0");

    h.pkts.clear();
    let btn_rel = pen_sample(MOTION_ACTION_BUTTON_RELEASE, 120, 410.0, 610.0, 0.75);
    h.stylus(btn_rel);
    assert!(
        !h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_TOUCH && e.value == 0)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.code == BTN_STYLUS && e.value == 0)
    );

    // Combo-digitizer POINTER_DOWN/POINTER_UP normalization relative to stylus pointer index.
    assert_eq!(
        normalize_stylus_action(MOTION_ACTION_POINTER_DOWN, 1, 1),
        Some(MOTION_ACTION_DOWN)
    );
    assert_eq!(
        normalize_stylus_action(MOTION_ACTION_POINTER_DOWN, 0, 1),
        None
    );
    assert_eq!(
        normalize_stylus_action(MOTION_ACTION_POINTER_UP, 1, 1),
        Some(MOTION_ACTION_UP)
    );
    assert_eq!(
        normalize_stylus_action(MOTION_ACTION_POINTER_UP, 0, 1),
        None
    );

    // Unnormalized POINTER_DOWN/POINTER_UP directly on StylusEngine also cannot break BTN_TOUCH.
    h.pkts.clear();
    h.stylus(pen_sample(
        MOTION_ACTION_POINTER_DOWN,
        130,
        415.0,
        615.0,
        0.75,
    ));
    h.stylus(pen_sample(
        MOTION_ACTION_POINTER_UP,
        135,
        415.0,
        615.0,
        0.75,
    ));
    assert!(h.pkts.evdev.is_empty());
}

#[test]
fn canceled_stylus_up_and_mmb_lifecycle_never_leak_buttons_or_indicator() {
    let mut h = Harness::new(TouchMode::Multitouch);

    // 1. Canceled stylus UP leaves proximity cleanly and clears indicator without 60 ms wait.
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 100, 300.0, 400.0, 0.8));
    h.pkts.clear();
    let mut canceled_up = pen_sample(MOTION_ACTION_UP, 120, 300.0, 400.0, 0.0);
    canceled_up.canceled = true;
    h.stylus(canceled_up);
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_STYLUS && e.code == BTN_TOUCH && e.value == 0)
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_STYLUS && e.code == BTN_TOOL_PEN && e.value == 0)
    );
    assert!(!h.engine.stylus_indicator().in_proximity);

    // 2. Non-hover MMB pen drag clears StylusIndicator.in_proximity immediately on UP.
    h.engine
        .set_companion_mode(true, 200, &mut h.pkts, &mut h.ui);
    h.engine
        .set_express_mmb_armed(true, 200, &mut h.pkts, &mut h.ui);
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 210, 400.0, 500.0, 0.9));
    assert!(h.engine.stylus_indicator().in_proximity);
    h.stylus(pen_sample(MOTION_ACTION_UP, 230, 450.0, 520.0, 0.0));
    assert!(!h.engine.stylus_indicator().in_proximity);

    // 3. Switching to TabletMode::Off mid-MMB-drag releases BTN_MIDDLE=0 cleanly.
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 300, 400.0, 500.0, 0.9));
    h.pkts.clear();
    h.engine.set_tablet_config(
        TabletConfig {
            mode: TabletMode::Off,
            force_proportions: true,
            area_scale: 1.0,
            left_handed: false,
        },
        320,
        &mut h.pkts,
        &mut h.ui,
    );
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_MIDDLE && e.value == 0)
    );

    // 4. Leaving companion mode mid-MMB-drag releases BTN_MIDDLE=0 AND disarms express_mmb_armed.
    h.engine
        .set_tablet_config(TabletConfig::default(), 350, &mut h.pkts, &mut h.ui);
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 360, 400.0, 500.0, 0.9));
    h.pkts.clear();
    h.ui.clear();
    h.engine
        .set_companion_mode(false, 380, &mut h.pkts, &mut h.ui);
    assert!(!h.engine.is_express_mmb_armed());
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_REL_MOUSE && e.code == BTN_MIDDLE && e.value == 0)
    );
    assert!(
        h.ui.ui
            .contains(&DisplayInputEvent::ExpressMmbChanged { armed: false })
    );
    // Subsequent phone stylus stroke draws normally on DEV_STYLUS with BTN_TOUCH=1.
    h.pkts.clear();
    h.stylus(pen_sample(MOTION_ACTION_DOWN, 400, 400.0, 500.0, 0.7));
    assert!(
        h.pkts
            .evdev
            .iter()
            .any(|e| e.dev_idx == DEV_STYLUS && e.code == BTN_TOUCH && e.value == 1)
    );
}

#[test]
fn stylus_tail_button_toggles_pen_and_eraser_and_consumes_repeat_and_up() {
    let mut h = Harness::new(TouchMode::Multitouch);
    h.stylus(pen_sample(
        MOTION_ACTION_HOVER_ENTER,
        100,
        500.0,
        1000.0,
        0.0,
    ));
    h.pkts.clear();

    // First KEY_ACTION_DOWN (repeat=0) toggles Pen -> Eraser in strict 2-frame sequence.
    assert!(h.engine.process_key(
        KEY_ACTION_DOWN,
        0,
        AKEYCODE_STYLUS_BUTTON_TAIL,
        0,
        120,
        &mut h.pkts,
        &mut h.ui,
    ));
    assert_eq!(h.engine.stylus_indicator().tool, StylusTool::Eraser);
    assert_eq!(h.pkts.evdev_packets.len(), 2);
    assert!(h.pkts.evdev.iter().all(|e| e.dev_idx != DEV_KEYBOARD));
    assert_eq!(
        (
            h.pkts.evdev_packets[0][0].code,
            h.pkts.evdev_packets[0][0].value
        ),
        (BTN_TOOL_PEN, 0)
    );
    assert_eq!(
        (
            h.pkts.evdev_packets[1][0].code,
            h.pkts.evdev_packets[1][0].value
        ),
        (BTN_TOOL_RUBBER, 1)
    );

    // Held repeat event is consumed without toggling again.
    h.pkts.clear();
    assert!(h.engine.process_key(
        KEY_ACTION_DOWN,
        0,
        AKEYCODE_STYLUS_BUTTON_TAIL,
        1,
        130,
        &mut h.pkts,
        &mut h.ui,
    ));
    assert_eq!(h.engine.stylus_indicator().tool, StylusTool::Eraser);
    assert!(h.pkts.evdev.is_empty());

    // Paired KEY_ACTION_UP is consumed without emitting keyboard or stylus events.
    assert!(h.engine.process_key(
        KEY_ACTION_UP,
        0,
        AKEYCODE_STYLUS_BUTTON_TAIL,
        0,
        140,
        &mut h.pkts,
        &mut h.ui,
    ));
    assert_eq!(h.engine.stylus_indicator().tool, StylusTool::Eraser);
    assert!(h.pkts.evdev.is_empty());

    // Second tap toggles Eraser -> Pen even if hardware provides a non-zero scan_code.
    assert!(h.engine.process_key(
        KEY_ACTION_DOWN,
        42,
        AKEYCODE_STYLUS_BUTTON_TAIL,
        0,
        160,
        &mut h.pkts,
        &mut h.ui,
    ));
    assert_eq!(h.engine.stylus_indicator().tool, StylusTool::Pen);
    assert_eq!(h.pkts.evdev_packets.len(), 2);
    assert!(h.pkts.evdev.iter().all(|e| e.dev_idx != DEV_KEYBOARD));
    assert_eq!(
        (
            h.pkts.evdev_packets[0][0].code,
            h.pkts.evdev_packets[0][0].value
        ),
        (BTN_TOOL_RUBBER, 0)
    );
    assert_eq!(
        (
            h.pkts.evdev_packets[1][0].code,
            h.pkts.evdev_packets[1][0].value
        ),
        (BTN_TOOL_PEN, 1)
    );
}
