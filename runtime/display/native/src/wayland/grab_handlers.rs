//! Smithay `PointerGrab` and `TouchGrab` trait implementations backing interactive WM move/resize.

use smithay::backend::input::ButtonState;
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
    GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
    GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData,
    MotionEvent as PointerMotionEvent, PointerGrab, PointerInnerHandle, RelativeMotionEvent,
};
use smithay::input::touch::{
    DownEvent, GrabStartData as TouchGrabStartData, MotionEvent as TouchMotionEvent,
    OrientationEvent, ShapeEvent, TouchGrab, TouchInnerHandle, UpEvent,
};
use smithay::utils::{Logical, Point};
use wayland_server::protocol::wl_surface::WlSurface;

use super::grab::{
    MoveGrabData, ResizeGrabData, apply_move_motion, apply_resize_motion, finish_resize_grab,
};
use super::shell::ToplevelId;
use super::state::CompositorState;

pub(super) enum WmGrabKind {
    Move(MoveGrabData),
    Resize(ResizeGrabData),
}

impl WmGrabKind {
    fn toplevel_id(&self) -> ToplevelId {
        match self {
            Self::Move(m) => m.toplevel_id,
            Self::Resize(r) => r.toplevel_id,
        }
    }

    fn on_motion(&mut self, data: &mut CompositorState, x: f64, y: f64) {
        match self {
            Self::Move(m) => apply_move_motion(data, m, x, y),
            Self::Resize(r) => apply_resize_motion(data, r, x, y),
        }
    }

    fn on_unset(&self, data: &mut CompositorState) {
        match self {
            Self::Move(_) => data.mark_scene_dirty(),
            Self::Resize(r) => finish_resize_grab(data, r.toplevel_id),
        }
    }
}

pub(super) struct WmPointerGrab {
    pub(super) start_data: PointerGrabStartData<CompositorState>,
    pub(super) kind: WmGrabKind,
}

pub(super) struct WmTouchGrab {
    pub(super) start_data: TouchGrabStartData<CompositorState>,
    pub(super) kind: WmGrabKind,
}

pub(super) fn pointer_grab_toplevel(grab: &dyn PointerGrab<CompositorState>) -> Option<ToplevelId> {
    grab.downcast_ref::<WmPointerGrab>()
        .map(|g| g.kind.toplevel_id())
}

pub(super) fn touch_grab_toplevel(grab: &dyn TouchGrab<CompositorState>) -> Option<ToplevelId> {
    grab.downcast_ref::<WmTouchGrab>()
        .map(|g| g.kind.toplevel_id())
}

impl PointerGrab<CompositorState> for WmPointerGrab {
    fn motion(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &PointerMotionEvent,
    ) {
        handle.motion(data, None, event);
        self.kind
            .on_motion(data, event.location.x, event.location.y);
    }

    fn relative_motion(
        &mut self,
        _data: &mut CompositorState,
        _handle: &mut PointerInnerHandle<'_, CompositorState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        _event: &RelativeMotionEvent,
    ) {
    }

    fn button(
        &mut self,
        data: &mut CompositorState,
        handle: &mut PointerInnerHandle<'_, CompositorState>,
        event: &ButtonEvent,
    ) {
        if event.state == ButtonState::Released && event.button == self.start_data.button {
            handle.unset_grab(self, data, event.serial, event.time, false);
        }
    }

    fn axis(
        &mut self,
        _data: &mut CompositorState,
        _handle: &mut PointerInnerHandle<'_, CompositorState>,
        _details: AxisFrame,
    ) {
    }

    fn frame(
        &mut self,
        _data: &mut CompositorState,
        _handle: &mut PointerInnerHandle<'_, CompositorState>,
    ) {
    }

    fn gesture_swipe_begin(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GestureSwipeBeginEvent,
    ) {
    }

    fn gesture_swipe_update(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GestureSwipeUpdateEvent,
    ) {
    }

    fn gesture_swipe_end(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GestureSwipeEndEvent,
    ) {
    }

    fn gesture_pinch_begin(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GesturePinchBeginEvent,
    ) {
    }

    fn gesture_pinch_update(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GesturePinchUpdateEvent,
    ) {
    }

    fn gesture_pinch_end(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GesturePinchEndEvent,
    ) {
    }

    fn gesture_hold_begin(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GestureHoldBeginEvent,
    ) {
    }

    fn gesture_hold_end(
        &mut self,
        _: &mut CompositorState,
        _: &mut PointerInnerHandle<'_, CompositorState>,
        _: &GestureHoldEndEvent,
    ) {
    }

    fn start_data(&self) -> &PointerGrabStartData<CompositorState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut CompositorState) {
        self.kind.on_unset(data);
    }
}

impl TouchGrab<CompositorState> for WmTouchGrab {
    fn down(
        &mut self,
        _: &mut CompositorState,
        _: &mut TouchInnerHandle<'_, CompositorState>,
        _: Option<(WlSurface, Point<f64, Logical>)>,
        _: &DownEvent,
    ) {
    }

    fn up(
        &mut self,
        data: &mut CompositorState,
        handle: &mut TouchInnerHandle<'_, CompositorState>,
        event: &UpEvent,
    ) {
        if event.slot == self.start_data.slot {
            handle.unset_grab(self, data);
        }
    }

    fn motion(
        &mut self,
        data: &mut CompositorState,
        _handle: &mut TouchInnerHandle<'_, CompositorState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &TouchMotionEvent,
    ) {
        if event.slot == self.start_data.slot {
            self.kind
                .on_motion(data, event.location.x, event.location.y);
        }
    }

    fn frame(&mut self, _: &mut CompositorState, _: &mut TouchInnerHandle<'_, CompositorState>) {}

    fn cancel(
        &mut self,
        data: &mut CompositorState,
        handle: &mut TouchInnerHandle<'_, CompositorState>,
    ) {
        handle.unset_grab(self, data);
    }

    fn shape(
        &mut self,
        _: &mut CompositorState,
        _: &mut TouchInnerHandle<'_, CompositorState>,
        _: &ShapeEvent,
    ) {
    }

    fn orientation(
        &mut self,
        _: &mut CompositorState,
        _: &mut TouchInnerHandle<'_, CompositorState>,
        _: &OrientationEvent,
    ) {
    }

    fn start_data(&self) -> &TouchGrabStartData<CompositorState> {
        &self.start_data
    }

    fn unset(&mut self, data: &mut CompositorState) {
        self.kind.on_unset(data);
    }
}
