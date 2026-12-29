//! 10-point direct multitouch state machine (`TouchMode::Multitouch`), including one-shot
//! right-click, 3-finger gestures (tap -> IME, swipe up -> Overview/Super, swipe left/right ->
//! window switch), and optional stationary long-press right-click (default OFF).

use crate::evdev::{
    ABS_MAX, ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TOOL_TYPE,
    ABS_MT_TRACKING_ID, ABS_X, ABS_Y, BTN_RIGHT, BTN_TOUCH, DEV_TOUCH, EV_ABS, EV_KEY, EvdevBatch,
    MAX_TOUCH_SLOTS, MT_TOOL_FINGER, MT_TOOL_PALM,
};
use crate::gesture::{
    LongPressTimer, ThreeFingerSwipe, ThreeFingerTracker, Viewport, emit_abs_click,
    emit_right_click_ui,
};
use crate::types::{
    DisplayInputEvent, MOTION_ACTION_CANCEL, MOTION_ACTION_DOWN, MOTION_ACTION_MOVE,
    MOTION_ACTION_POINTER_DOWN, MOTION_ACTION_POINTER_UP, MOTION_ACTION_UP, MotionSample,
    PacketSink, UiEventSink,
};

const MT_LONG_PRESS_MS: i64 = 450;
const MT_LONG_PRESS_SLOP_DP: f32 = 10.0;

#[derive(Clone, Copy, Debug)]
struct SlotEntry<K> {
    key: K,
    x: i32,
    y: i32,
}

/// Generic 10-slot Linux evdev Multi-Touch Protocol Type B slot tracker shared by
/// direct touchscreens (`DEV_TOUCH`) and virtual touchpads (`DEV_TOUCHPAD`).
pub struct MtSlotTracker<K> {
    slots: [Option<SlotEntry<K>>; MAX_TOUCH_SLOTS],
    primary_slot: Option<usize>,
    next_tracking_id: i32,
}

impl<K: Copy + Eq> Default for MtSlotTracker<K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + Eq> MtSlotTracker<K> {
    pub fn new() -> Self {
        Self {
            slots: [None; MAX_TOUCH_SLOTS],
            primary_slot: None,
            next_tracking_id: 1,
        }
    }

    pub fn active_count(&self) -> usize {
        self.slots.iter().filter(|e| e.is_some()).count()
    }

    pub fn count_matching(&self, pred: impl Fn(K) -> bool) -> usize {
        self.slots
            .iter()
            .filter(|e| e.is_some_and(|entry| pred(entry.key)))
            .count()
    }

    pub fn find_slot(&self, key: K) -> Option<usize> {
        self.slots
            .iter()
            .position(|e| e.is_some_and(|entry| entry.key == key))
    }

    /// Registers a new contact (or updates an already-active key) and returns `(slot, was_empty)`.
    pub fn down(
        &mut self,
        key: K,
        x: i32,
        y: i32,
        ts: i64,
        batch: &mut EvdevBatch,
    ) -> Option<(usize, bool)> {
        if let Some(slot) = self.find_slot(key) {
            if let Some(entry) = &mut self.slots[slot] {
                entry.x = x;
                entry.y = y;
            }
            batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
            batch.add(EV_ABS, ABS_MT_POSITION_X, x, ts);
            batch.add(EV_ABS, ABS_MT_POSITION_Y, y, ts);
            if self.primary_slot == Some(slot) {
                batch.add(EV_ABS, ABS_X, x, ts);
                batch.add(EV_ABS, ABS_Y, y, ts);
            }
            return Some((slot, false));
        }

        let was_empty = self.active_count() == 0;
        let slot = self.slots.iter().position(Option::is_none)?;
        self.slots[slot] = Some(SlotEntry { key, x, y });
        let tid = self.alloc_tracking_id();
        batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
        // The tool type must precede the tracking ID: libinput samples it when the
        // contact begins, and a slot last retagged as a palm would ignore the touch.
        batch.add(EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_FINGER, ts);
        batch.add(EV_ABS, ABS_MT_TRACKING_ID, tid, ts);
        batch.add(EV_ABS, ABS_MT_POSITION_X, x, ts);
        batch.add(EV_ABS, ABS_MT_POSITION_Y, y, ts);
        if was_empty {
            self.primary_slot = Some(slot);
            batch.add(EV_KEY, BTN_TOUCH, 1, ts);
            batch.add(EV_ABS, ABS_X, x, ts);
            batch.add(EV_ABS, ABS_Y, y, ts);
        }
        Some((slot, was_empty))
    }

    pub fn move_contacts(
        &mut self,
        contacts: impl IntoIterator<Item = (K, i32, i32)>,
        ts: i64,
        batch: &mut EvdevBatch,
    ) {
        let mut primary_xy: Option<(i32, i32)> = None;
        for (key, x, y) in contacts {
            if let Some(slot) = self.find_slot(key) {
                if let Some(entry) = &mut self.slots[slot] {
                    entry.x = x;
                    entry.y = y;
                }
                batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
                batch.add(EV_ABS, ABS_MT_POSITION_X, x, ts);
                batch.add(EV_ABS, ABS_MT_POSITION_Y, y, ts);
                if self.primary_slot == Some(slot) {
                    primary_xy = Some((x, y));
                }
            }
        }
        if let Some((px, py)) = primary_xy {
            batch.add(EV_ABS, ABS_X, px, ts);
            batch.add(EV_ABS, ABS_Y, py, ts);
        }
    }

    pub fn up(&mut self, key: K, canceled: bool, ts: i64, batch: &mut EvdevBatch) -> bool {
        let Some(slot) = self.find_slot(key) else {
            return false;
        };
        batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
        if canceled {
            batch.add(EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM, ts);
        }
        batch.add(EV_ABS, ABS_MT_TRACKING_ID, -1, ts);
        self.slots[slot] = None;
        if self.primary_slot == Some(slot) {
            self.primary_slot = None;
        }
        self.sync_primary_after_removal(ts, batch);
        true
    }

    pub fn cancel_matching(
        &mut self,
        mut pred: impl FnMut(K) -> bool,
        ts: i64,
        batch: &mut EvdevBatch,
    ) -> bool {
        let mut had_any = false;
        for (slot, entry) in self.slots.iter_mut().enumerate() {
            if let Some(cur) = *entry
                && pred(cur.key)
            {
                batch.add(EV_ABS, ABS_MT_SLOT, slot as i32, ts);
                batch.add(EV_ABS, ABS_MT_TOOL_TYPE, MT_TOOL_PALM, ts);
                batch.add(EV_ABS, ABS_MT_TRACKING_ID, -1, ts);
                *entry = None;
                if self.primary_slot == Some(slot) {
                    self.primary_slot = None;
                }
                had_any = true;
            }
        }
        if had_any {
            self.sync_primary_after_removal(ts, batch);
        }
        had_any
    }

    pub fn cancel_all(&mut self, ts: i64, batch: &mut EvdevBatch) -> bool {
        self.cancel_matching(|_| true, ts, batch)
    }

    fn sync_primary_after_removal(&mut self, ts: i64, batch: &mut EvdevBatch) {
        if self.active_count() == 0 {
            self.primary_slot = None;
            batch.add(EV_KEY, BTN_TOUCH, 0, ts);
        } else if self.primary_slot.is_none()
            && let Some((slot, entry)) = self
                .slots
                .iter()
                .enumerate()
                .find_map(|(i, e)| e.map(|v| (i, v)))
        {
            self.primary_slot = Some(slot);
            batch.add(EV_ABS, ABS_X, entry.x, ts);
            batch.add(EV_ABS, ABS_Y, entry.y, ts);
        }
    }

    fn alloc_tracking_id(&mut self) -> i32 {
        let id = self.next_tracking_id;
        self.next_tracking_id = if id >= ABS_MAX { 1 } else { id + 1 };
        id
    }
}

pub struct MultitouchEngine {
    slots: MtSlotTracker<i32>,
    long_press_enabled: bool,
    long_press: LongPressTimer,
    three_finger: ThreeFingerTracker,
    suppress_until_up: bool,
}

impl Default for MultitouchEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl MultitouchEngine {
    pub fn new() -> Self {
        Self {
            slots: MtSlotTracker::new(),
            long_press_enabled: false,
            long_press: LongPressTimer::new(),
            three_finger: ThreeFingerTracker::new(),
            suppress_until_up: false,
        }
    }

    pub fn set_long_press_enabled(&mut self, enabled: bool, ui: &mut dyn UiEventSink) {
        self.long_press_enabled = enabled;
        if !enabled {
            self.long_press.cancel(ui);
        }
    }

    pub fn next_deadline_ms(&self) -> Option<i64> {
        self.long_press.next_deadline_ms()
    }

    pub fn on_timer(
        &mut self,
        now_ms: i64,
        viewport: &Viewport,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let Some(lp) = self.long_press.take_if_expired(now_ms) else {
            return;
        };
        self.cancel_touches(now_ms, packets);
        self.suppress_until_up = true;
        emit_abs_click(viewport, lp.x, lp.y, BTN_RIGHT, now_ms, packets);
        emit_right_click_ui(lp.x, lp.y, ui);
    }

    pub fn process(
        &mut self,
        sample: MotionSample<'_>,
        viewport: &Viewport,
        one_shot_right_click: &mut bool,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) -> Option<ThreeFingerSwipe> {
        if self.suppress_until_up {
            if matches!(sample.action, MOTION_ACTION_UP | MOTION_ACTION_CANCEL) {
                self.suppress_until_up = false;
            }
            return None;
        }

        if sample.action == MOTION_ACTION_DOWN && *one_shot_right_click {
            *one_shot_right_click = false;
            self.suppress_until_up = true;
            if let Some(p) = sample.points.first() {
                emit_abs_click(viewport, p.x, p.y, BTN_RIGHT, sample.time_ms, packets);
                emit_right_click_ui(p.x, p.y, ui);
            }
            ui.emit_ui(DisplayInputEvent::OneShotRightClickChanged { armed: false });
            return None;
        }

        if self.three_finger.is_active() {
            return self.handle_three_finger(sample, viewport, ui);
        }

        if sample.action == MOTION_ACTION_POINTER_DOWN && sample.points.len() >= 3 {
            self.long_press.cancel(ui);
            self.cancel_touches(sample.time_ms, packets);
            self.three_finger.start(sample.points, sample.time_ms);
            return None;
        }

        self.process_touch_slots(sample, viewport, packets, ui);
        None
    }

    pub fn cancel_all(
        &mut self,
        time_ms: i64,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        self.long_press.cancel(ui);
        self.cancel_touches(time_ms, packets);
        self.three_finger.reset();
        self.suppress_until_up = false;
    }

    fn handle_three_finger(
        &mut self,
        sample: MotionSample<'_>,
        viewport: &Viewport,
        ui: &mut dyn UiEventSink,
    ) -> Option<ThreeFingerSwipe> {
        match sample.action {
            MOTION_ACTION_MOVE => self.three_finger.on_move(sample.points, viewport),
            MOTION_ACTION_POINTER_UP => {
                if sample.canceled {
                    self.three_finger.reset();
                } else {
                    self.three_finger
                        .on_pointer_up(sample.points.len().saturating_sub(1));
                }
                None
            }
            MOTION_ACTION_UP => {
                if sample.canceled {
                    self.three_finger.reset();
                } else {
                    self.three_finger.finish_up(sample.time_ms, ui);
                }
                None
            }
            MOTION_ACTION_CANCEL => {
                self.three_finger.reset();
                None
            }
            _ => None,
        }
    }

    fn process_touch_slots(
        &mut self,
        sample: MotionSample<'_>,
        viewport: &Viewport,
        packets: &mut dyn PacketSink,
        ui: &mut dyn UiEventSink,
    ) {
        let ts = sample.time_ms;
        let mut batch = EvdevBatch::new(DEV_TOUCH, sample.points.len() * 4 + 7);
        match sample.action {
            MOTION_ACTION_DOWN | MOTION_ACTION_POINTER_DOWN => {
                let Some(p) = sample.points.get(sample.action_index) else {
                    return;
                };
                if sample.action == MOTION_ACTION_POINTER_DOWN {
                    self.long_press.cancel(ui);
                }
                if let Some((_, true)) = self.slots.down(
                    p.id,
                    viewport.norm_x(p.x),
                    viewport.norm_y(p.y),
                    ts,
                    &mut batch,
                ) && self.long_press_enabled
                {
                    self.long_press.arm(ts + MT_LONG_PRESS_MS, p.x, p.y, (), ui);
                }
            }
            MOTION_ACTION_MOVE => {
                if let Some(&p) = sample.points.first() {
                    self.long_press.cancel_if_moved(
                        p,
                        MT_LONG_PRESS_SLOP_DP * viewport.px_per_dp(),
                        ui,
                    );
                }
                self.slots.move_contacts(
                    sample
                        .points
                        .iter()
                        .map(|p| (p.id, viewport.norm_x(p.x), viewport.norm_y(p.y))),
                    ts,
                    &mut batch,
                );
            }
            MOTION_ACTION_POINTER_UP | MOTION_ACTION_UP => {
                self.long_press.cancel(ui);
                if let Some(p) = sample.points.get(sample.action_index) {
                    self.slots.up(p.id, sample.canceled, ts, &mut batch);
                }
            }
            MOTION_ACTION_CANCEL => {
                self.long_press.cancel(ui);
                self.slots.cancel_all(ts, &mut batch);
            }
            _ => return,
        }
        if !batch.is_empty() {
            batch.syn(ts);
            batch.flush(packets);
        }
    }

    fn cancel_touches(&mut self, ts: i64, packets: &mut dyn PacketSink) {
        let mut batch = EvdevBatch::new(DEV_TOUCH, MAX_TOUCH_SLOTS * 3 + 2);
        if self.slots.cancel_all(ts, &mut batch) {
            batch.syn(ts);
            batch.flush(packets);
        }
    }
}
