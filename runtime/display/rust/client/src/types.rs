//! Shared input configuration, touch/gesture feedback enums, and UI event types exchanged between
//! `libasl.display.client.so` and `runtime/display/kotlin/client`.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum TouchMode {
    Touchpad,
    TouchPointer,
    Multitouch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum GestureFeedback {
    RightClick,
    DragLockOn,
    DragLockOff,
    ThreeFingerAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum TouchVisual {
    Tap,
    RightClick,
    LongPressStart,
    LongPressCancel,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct SafeInsets {
    pub top: i32,
    pub bottom: i32,
    pub left: i32,
    pub right: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct CursorSpan {
    pub top: f32,
    pub bottom: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct ImeViewport {
    pub occluded_bottom_px: i32,
    pub cutout_top_px: i32,
    pub cursor: Option<CursorSpan>,
    pub insets_reserved: bool,
}

#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum DisplayInputEvent {
    ViewportChanged { zoom: f32, pan_x: f32, pan_y: f32 },
    ThreeFingerTap,
    GestureFeedback { feedback: GestureFeedback },
    TouchVisual { kind: TouchVisual, x: f32, y: f32 },
    DragLockChanged { locked: bool },
    StickyModifiersChanged { codes: Vec<i32> },
    OneShotRightClickChanged { armed: bool },
    SafeInsetsChanged { insets: SafeInsets },
    SoftKeyboardVisibilityChanged { visible: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchPoint {
    pub id: i32,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct MotionSample<'a> {
    pub action: i32,
    pub action_index: usize,
    pub time_ms: i64,
    pub points: &'a [TouchPoint],
}

#[derive(Clone, Copy, Debug)]
pub struct PointerMotionEvent {
    pub action: i32,
    pub time_ms: i64,
    pub x: f32,
    pub y: f32,
    pub vscroll: f32,
    pub hscroll: f32,
    pub button_state: i32,
    pub relative: bool,
}

/// Action constants matching Android `AMOTION_EVENT_ACTION_*` and `AKEY_EVENT_ACTION_*`.
pub const MOTION_ACTION_DOWN: i32 = 0;
pub const MOTION_ACTION_UP: i32 = 1;
pub const MOTION_ACTION_MOVE: i32 = 2;
pub const MOTION_ACTION_CANCEL: i32 = 3;
pub const MOTION_ACTION_POINTER_DOWN: i32 = 5;
pub const MOTION_ACTION_POINTER_UP: i32 = 6;
pub const MOTION_ACTION_HOVER_MOVE: i32 = 7;
pub const MOTION_ACTION_SCROLL: i32 = 8;
pub const MOTION_ACTION_HOVER_ENTER: i32 = 9;
pub const MOTION_ACTION_BUTTON_PRESS: i32 = 11;
pub const MOTION_ACTION_BUTTON_RELEASE: i32 = 12;

pub const KEY_ACTION_DOWN: i32 = 0;
pub const KEY_ACTION_UP: i32 = 1;

pub const BUTTON_PRIMARY: i32 = 1 << 0;
pub const BUTTON_SECONDARY: i32 = 1 << 1;
pub const BUTTON_TERTIARY: i32 = 1 << 2;
pub const BUTTON_BACK: i32 = 1 << 3;
pub const BUTTON_FORWARD: i32 = 1 << 4;

/// Sink receiving encoded `SOCK_SEQPACKET` packets (evdev `0..=3` or IME `0xFE`).
pub trait PacketSink {
    fn send_packet(&mut self, bytes: &[u8]);
}

/// Sink receiving low-frequency UI feedback events for display client HUD/viewport state.
pub trait UiEventSink {
    fn emit_ui(&mut self, event: DisplayInputEvent);
}

/// Monotonic instance-generation tracker preventing a stale Activity instance's teardown from
/// clobbering a newly recreated Activity's active runtime state or `ALooper`.
#[derive(Debug, Default)]
pub struct SessionTokenGuard {
    next_token: std::sync::atomic::AtomicU64,
    active_token: std::sync::atomic::AtomicU64,
}

impl SessionTokenGuard {
    pub const fn new() -> Self {
        Self {
            next_token: std::sync::atomic::AtomicU64::new(1),
            active_token: std::sync::atomic::AtomicU64::new(0),
        }
    }

    pub fn claim(&self) -> u64 {
        let token = self
            .next_token
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.active_token
            .store(token, std::sync::atomic::Ordering::Release);
        token
    }

    pub fn is_active(&self, token: u64) -> bool {
        token != 0 && self.active_token.load(std::sync::atomic::Ordering::Acquire) == token
    }

    pub fn release_if_active(&self, token: u64) -> bool {
        token != 0
            && self
                .active_token
                .compare_exchange(
                    token,
                    0,
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_ok()
    }
}
