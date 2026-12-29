//! Unified stylus & external graphics tablet engine sharing evdev framing across `DEV_STYLUS`
//! (`event4`) and `DEV_GRAPHICS_TABLET` (`event5`).
//!
//! Features:
//! - Spherical tilt conversion and 180° left-handed flip (`tablet::spherical_tilt_deg`)
//! - Strict 2-frame pen↔eraser switches via `StylusEvdevEmitter`
//! - 60 ms proximity-out debounce (`PROXIMITY_OUT_DEBOUNCE_MS`) avoiding hover-to-down flicker
//! - ExpressKeys `MMB` pen-drag override (suppresses `BTN_TOUCH` and emits `DEV_REL_MOUSE`
//!   `BTN_MIDDLE=1` + physical-mm relative deltas)
//! - Throttled live `StylusIndicator` and deduplicated `TabletActiveArea` UI reporting.

mod emitter;
pub mod palm_guard;
pub mod tablet;

use std::collections::HashMap;

use crate::evdev::{DEV_GRAPHICS_TABLET, DEV_STYLUS, DISTANCE_MAX};
use crate::gesture::Viewport;
use crate::pointer::curve::CursorKinematics;
pub use crate::stylus::emitter::normalize_stylus_action;
use crate::stylus::emitter::{
    StylusEvdevEmitter, StylusFrame, decode_stylus_buttons, emit_rel_mmb_button,
    emit_rel_mmb_delta, normalize_pressure,
};
use crate::stylus::tablet::{GraphicsTabletMapper, spherical_tilt_deg};
use crate::types::{
    DisplayInputEvent, MOTION_ACTION_BUTTON_PRESS, MOTION_ACTION_BUTTON_RELEASE,
    MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_HOVER_ENTER, MOTION_ACTION_HOVER_EXIT,
    MOTION_ACTION_HOVER_MOVE, MOTION_ACTION_MOVE, MOTION_ACTION_UP, PacketSink, StylusIndicator,
    StylusSample, StylusTool, TabletActiveArea, TabletConfig, TabletMode, UiEventSink,
};

/// Debounce window before leaving proximity on `HOVER_EXIT` or `UP`, preventing flicker across
/// Android's `HOVER_EXIT -> DOWN` transition and non-hover stylus lifts.
pub const PROXIMITY_OUT_DEBOUNCE_MS: i64 = 60;
const INDICATOR_THROTTLE_MS: i64 = 16;

/// Outcome passed back to `InputEngine` so `StylusPalmGuard` stays synchronized with pen state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StylusPalmSignal {
    None,
    Active,
    Inactive,
}

pub struct StylusEngine {
    mapper: GraphicsTabletMapper,
    emitter: StylusEvdevEmitter,
    distance_ranges: HashMap<i32, (f32, f32)>,
    eraser_override: bool,
    express_mmb_armed: bool,
    mmb_dragging: bool,
    mmb_last_x: f32,
    mmb_last_y: f32,
    mmb_kinematics: CursorKinematics,
    proximity_out_deadline_ms: Option<i64>,
    last_area: TabletActiveArea,
    indicator: StylusIndicator,
    last_indicator_emit_ms: i64,
}

impl Default for StylusEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl StylusEngine {
    pub fn new() -> Self {
        Self {
            mapper: GraphicsTabletMapper::new(),
            emitter: StylusEvdevEmitter::default(),
            distance_ranges: HashMap::new(),
            eraser_override: false,
            express_mmb_armed: false,
            mmb_dragging: false,
            mmb_last_x: 0.0,
            mmb_last_y: 0.0,
            mmb_kinematics: CursorKinematics::new(),
            proximity_out_deadline_ms: None,
            last_area: TabletActiveArea::default(),
            indicator: StylusIndicator::default(),
            last_indicator_emit_ms: i64::MIN / 2,
        }
    }

    pub fn tablet_config(&self) -> TabletConfig {
        self.mapper.config()
    }

    pub fn tablet_active_area(&self) -> TabletActiveArea {
        self.last_area
    }

    pub fn stylus_indicator(&self) -> StylusIndicator {
        self.indicator
    }

    pub fn is_express_mmb_armed(&self) -> bool {
        self.express_mmb_armed
    }

    pub fn is_pen_only(&self, companion_mode: bool) -> bool {
        companion_mode && self.mapper.config().mode == TabletMode::PenOnly
    }

    pub fn register_distance_range(&mut self, device_id: i32, min: f32, max: f32) {
        if min.is_finite() && max.is_finite() && max > min {
            self.distance_ranges.insert(device_id, (min, max));
        }
    }

    pub fn set_tablet_config(
        &mut self,
        config: TabletConfig,
        viewport: &Viewport,
        companion_mode: bool,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.mapper.set_config(config);
        if companion_mode && config.mode == TabletMode::Off {
            self.leave_proximity_if_active(now_ms, packets, ui);
        }
        self.refresh_active_area(viewport, companion_mode, ui);
    }

    pub fn set_external_display_size(
        &mut self,
        width: i32,
        height: i32,
        viewport: &Viewport,
        companion_mode: bool,
        ui: &mut dyn UiEventSink,
    ) {
        self.mapper.set_external_display_size(width, height);
        self.refresh_active_area(viewport, companion_mode, ui);
    }

    pub fn refresh_active_area(
        &mut self,
        viewport: &Viewport,
        companion_mode: bool,
        ui: &mut dyn UiEventSink,
    ) {
        let next = self.mapper.active_area(viewport, companion_mode);
        if next != self.last_area {
            self.last_area = next;
            ui.emit_ui(DisplayInputEvent::TabletActiveAreaChanged { area: next });
        }
    }

    pub fn set_express_mmb_armed(
        &mut self,
        armed: bool,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if self.express_mmb_armed == armed {
            return;
        }
        self.express_mmb_armed = armed;
        if !armed && self.mmb_dragging {
            self.end_mmb_drag(now_ms, packets);
            if !self.emitter.is_active() {
                self.clear_indicator_if_visible(now_ms, ui);
            }
        }
        ui.emit_ui(DisplayInputEvent::ExpressMmbChanged { armed });
    }

    /// Toggles pen↔eraser override (e.g. stylus barrel double-click). Performs a strict 2-frame
    /// evdev tool switch immediately if the stylus is currently in proximity.
    pub fn on_pencil_double_click(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> StylusTool {
        self.eraser_override = !self.eraser_override;
        let next_tool = if self.eraser_override {
            StylusTool::Eraser
        } else {
            StylusTool::Pen
        };
        if let Some(cur) = self.emitter.active()
            && cur.tool != next_tool
        {
            let frame = StylusFrame {
                tool: next_tool,
                touching: cur.touching,
                btn1: cur.btn1,
                btn2: cur.btn2,
                abs_x: cur.last_abs_x,
                abs_y: cur.last_abs_y,
                pressure: cur.last_pressure,
                tilt_x: cur.last_tilt_x,
                tilt_y: cur.last_tilt_y,
                distance: cur.last_distance,
            };
            self.emitter.emit_frame(cur.dev_idx, frame, now_ms, packets);
        }
        if self.indicator.tool != next_tool {
            let mut next_ind = self.indicator;
            next_ind.tool = next_tool;
            self.publish_indicator(next_ind, now_ms, true, ui);
        }
        next_tool
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        self.proximity_out_deadline_ms
    }

    pub fn on_timer(
        &mut self,
        now_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        if let Some(deadline) = self.proximity_out_deadline_ms
            && now_ms >= deadline
        {
            self.proximity_out_deadline_ms = None;
            self.leave_proximity_if_active(now_ms, packets, ui);
        }
    }

    pub fn process(
        &mut self,
        sample: StylusSample,
        viewport: &Viewport,
        companion_mode: bool,
        sensitivity: f32,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> StylusPalmSignal {
        let Some(dev_idx) = self.target_device(companion_mode) else {
            return StylusPalmSignal::None;
        };
        let ts = sample.time_ms;
        let left_handed = companion_mode && self.mapper.config().left_handed;

        if sample.action == MOTION_ACTION_CANCEL
            || (sample.canceled && sample.action == MOTION_ACTION_UP)
        {
            self.leave_proximity_if_active(ts, packets, ui);
            return StylusPalmSignal::Inactive;
        }
        if sample.action == MOTION_ACTION_HOVER_EXIT {
            if self.emitter.is_active() {
                self.proximity_out_deadline_ms = Some(ts.saturating_add(PROXIMITY_OUT_DEBOUNCE_MS));
            }
            return StylusPalmSignal::Inactive;
        }
        if self.handle_mmb_override(sample, viewport, left_handed, sensitivity, packets, ui) {
            return if sample.action == MOTION_ACTION_UP {
                StylusPalmSignal::Inactive
            } else {
                StylusPalmSignal::Active
            };
        }
        if !matches!(
            sample.action,
            MOTION_ACTION_DOWN
                | MOTION_ACTION_MOVE
                | MOTION_ACTION_UP
                | MOTION_ACTION_HOVER_ENTER
                | MOTION_ACTION_HOVER_MOVE
                | MOTION_ACTION_BUTTON_PRESS
                | MOTION_ACTION_BUTTON_RELEASE
        ) {
            return StylusPalmSignal::None;
        }

        self.emit_stylus_sample(
            dev_idx,
            sample,
            viewport,
            companion_mode,
            left_handed,
            packets,
            ui,
        )
    }

    pub fn leave_proximity_if_active(
        &mut self,
        ts: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.end_mmb_drag(ts, packets);
        self.proximity_out_deadline_ms = None;
        self.emitter.leave_proximity(ts, packets);
        self.clear_indicator_if_visible(ts, ui);
    }

    fn clear_indicator_if_visible(&mut self, ts: i64, ui: &mut dyn UiEventSink) {
        if self.indicator.in_proximity || self.indicator.touching {
            let next = StylusIndicator {
                in_proximity: false,
                touching: false,
                tool: self.indicator.tool,
                x_px: self.indicator.x_px,
                y_px: self.indicator.y_px,
                pressure: 0.0,
            };
            self.publish_indicator(next, ts, true, ui);
        }
    }

    pub fn release_all(&mut self, ts: i64, packets: &mut dyn PacketSink, ui: &mut dyn UiEventSink) {
        self.end_mmb_drag(ts, packets);
        if self.express_mmb_armed {
            self.express_mmb_armed = false;
            ui.emit_ui(DisplayInputEvent::ExpressMmbChanged { armed: false });
        }
        self.leave_proximity_if_active(ts, packets, ui);
    }

    fn build_stylus_frame(
        &self,
        dev_idx: u8,
        sample: StylusSample,
        viewport: &Viewport,
        companion_mode: bool,
        left_handed: bool,
        touching: bool,
    ) -> StylusFrame {
        let tool = self.resolve_tool(sample.tool);
        let (abs_x, abs_y) = if dev_idx == DEV_GRAPHICS_TABLET {
            self.mapper
                .map_point(sample.x, sample.y, viewport, companion_mode)
        } else {
            (viewport.norm_x(sample.x), viewport.norm_y(sample.y))
        };
        let (tilt_x, tilt_y) = spherical_tilt_deg(sample.tilt, sample.orientation, left_handed);
        let is_button_event = matches!(
            sample.action,
            MOTION_ACTION_BUTTON_PRESS | MOTION_ACTION_BUTTON_RELEASE
        );
        let pressure = if is_button_event
            && touching
            && (!sample.pressure.is_finite() || sample.pressure <= 0.0)
        {
            self.emitter.active().map_or(0, |cur| cur.last_pressure)
        } else {
            normalize_pressure(sample.pressure, touching)
        };
        let distance = self.normalize_distance(sample.device_id, sample.distance, touching);
        let (btn1, btn2) = decode_stylus_buttons(sample.button_state);
        StylusFrame {
            tool,
            touching,
            btn1,
            btn2,
            abs_x,
            abs_y,
            pressure,
            tilt_x,
            tilt_y,
            distance,
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Sample emission needs device, mapping context, and output sinks"
    )]
    fn emit_stylus_sample(
        &mut self,
        dev_idx: u8,
        sample: StylusSample,
        viewport: &Viewport,
        companion_mode: bool,
        left_handed: bool,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> StylusPalmSignal {
        let ts = sample.time_ms;
        let touching = match sample.action {
            MOTION_ACTION_DOWN | MOTION_ACTION_MOVE => true,
            MOTION_ACTION_BUTTON_PRESS | MOTION_ACTION_BUTTON_RELEASE => {
                self.emitter.active().is_some_and(|cur| cur.touching)
            }
            _ => false,
        };
        let is_up = sample.action == MOTION_ACTION_UP;
        self.proximity_out_deadline_ms =
            is_up.then(|| ts.saturating_add(PROXIMITY_OUT_DEBOUNCE_MS));

        let frame = self.build_stylus_frame(
            dev_idx,
            sample,
            viewport,
            companion_mode,
            left_handed,
            touching,
        );
        self.emitter.emit_frame(dev_idx, frame, ts, packets);

        let force_ui = !self.indicator.in_proximity
            || self.indicator.touching != touching
            || self.indicator.tool != frame.tool
            || matches!(
                sample.action,
                MOTION_ACTION_DOWN
                    | MOTION_ACTION_UP
                    | MOTION_ACTION_HOVER_ENTER
                    | MOTION_ACTION_BUTTON_PRESS
                    | MOTION_ACTION_BUTTON_RELEASE
            );
        self.publish_indicator(
            StylusIndicator {
                in_proximity: true,
                touching,
                tool: frame.tool,
                x_px: sample.x,
                y_px: sample.y,
                pressure: if touching {
                    sample.pressure.clamp(0.0, 1.0)
                } else {
                    0.0
                },
            },
            ts,
            force_ui,
            ui,
        );

        if is_up {
            StylusPalmSignal::Inactive
        } else {
            StylusPalmSignal::Active
        }
    }

    fn target_device(&self, companion_mode: bool) -> Option<u8> {
        if !companion_mode {
            Some(DEV_STYLUS)
        } else if self.mapper.config().mode == TabletMode::Off {
            None
        } else {
            Some(DEV_GRAPHICS_TABLET)
        }
    }

    fn resolve_tool(&self, raw: StylusTool) -> StylusTool {
        match raw {
            StylusTool::Eraser => StylusTool::Eraser,
            StylusTool::Pen if self.eraser_override => StylusTool::Eraser,
            StylusTool::Pen => StylusTool::Pen,
        }
    }

    fn handle_mmb_override(
        &mut self,
        sample: StylusSample,
        viewport: &Viewport,
        left_handed: bool,
        sensitivity: f32,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> bool {
        let ts = sample.time_ms;
        match sample.action {
            MOTION_ACTION_DOWN if self.express_mmb_armed => {
                self.start_mmb_drag(sample, packets, ui);
                true
            }
            MOTION_ACTION_MOVE if self.mmb_dragging => {
                self.step_mmb_drag(sample, viewport, left_handed, sensitivity, packets, ui);
                true
            }
            MOTION_ACTION_UP if self.mmb_dragging => {
                self.end_mmb_drag(ts, packets);
                if self.emitter.is_active() {
                    self.proximity_out_deadline_ms =
                        Some(ts.saturating_add(PROXIMITY_OUT_DEBOUNCE_MS));
                } else {
                    self.clear_indicator_if_visible(ts, ui);
                }
                true
            }
            _ => false,
        }
    }

    fn start_mmb_drag(
        &mut self,
        sample: StylusSample,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let ts = sample.time_ms;
        self.proximity_out_deadline_ms = None;
        self.emitter.lift_tip_if_touching(ts, packets);
        self.mmb_dragging = true;
        self.mmb_last_x = sample.x;
        self.mmb_last_y = sample.y;
        self.mmb_kinematics.reset_all();
        emit_rel_mmb_button(true, ts, packets);
        self.publish_indicator(
            StylusIndicator {
                in_proximity: true,
                touching: false,
                tool: self.resolve_tool(sample.tool),
                x_px: sample.x,
                y_px: sample.y,
                pressure: 0.0,
            },
            ts,
            true,
            ui,
        );
    }

    fn step_mmb_drag(
        &mut self,
        sample: StylusSample,
        viewport: &Viewport,
        left_handed: bool,
        sensitivity: f32,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let ts = sample.time_ms;
        let (mut dx_mm, mut dy_mm) =
            viewport.delta_mm(sample.x - self.mmb_last_x, sample.y - self.mmb_last_y);
        self.mmb_last_x = sample.x;
        self.mmb_last_y = sample.y;
        if left_handed {
            dx_mm = -dx_mm;
            dy_mm = -dy_mm;
        }
        let (rx, ry) = self
            .mmb_kinematics
            .step_linear_mm(dx_mm, dy_mm, sensitivity);
        emit_rel_mmb_delta(rx, ry, ts, packets);
        self.publish_indicator(
            StylusIndicator {
                in_proximity: true,
                touching: false,
                tool: self.resolve_tool(sample.tool),
                x_px: sample.x,
                y_px: sample.y,
                pressure: 0.0,
            },
            ts,
            false,
            ui,
        );
    }

    fn end_mmb_drag(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        if self.mmb_dragging {
            self.mmb_dragging = false;
            self.mmb_kinematics.reset_all();
            emit_rel_mmb_button(false, ts, packets);
        }
    }

    fn normalize_distance(&self, device_id: i32, raw: f32, touching: bool) -> i32 {
        if touching || !raw.is_finite() || raw <= 0.0 {
            return 0;
        }
        let norm = if let Some(&(min, max)) = self.distance_ranges.get(&device_id) {
            ((raw - min) / (max - min)).clamp(0.0, 1.0)
        } else {
            raw.clamp(0.0, 1.0)
        };
        (norm * DISTANCE_MAX as f32).round() as i32
    }

    fn publish_indicator(
        &mut self,
        next: StylusIndicator,
        now_ms: i64,
        force: bool,
        ui: &mut dyn UiEventSink,
    ) {
        let should_emit = force
            || (now_ms.saturating_sub(self.last_indicator_emit_ms) >= INDICATOR_THROTTLE_MS
                && ((next.x_px - self.indicator.x_px).hypot(next.y_px - self.indicator.y_px)
                    >= 1.0
                    || (next.pressure - self.indicator.pressure).abs() >= 0.02));
        self.indicator = next;
        if should_emit {
            self.last_indicator_emit_ms = now_ms;
            ui.emit_ui(DisplayInputEvent::StylusIndicatorChanged { indicator: next });
        }
    }
}
