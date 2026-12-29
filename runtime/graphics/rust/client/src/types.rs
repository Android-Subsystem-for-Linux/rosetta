//! Shared input configuration, touch/gesture/stylus feedback enums, and UI event types exchanged
//! between `libasl.graphics.client.so` and `runtime/graphics/kotlin/client`.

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

/// Logical input device target for per-device physical geometry packets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum InputDevice {
    Touch,
    Keyboard,
    RelMouse,
    AbsMouse,
    Stylus,
    GraphicsTablet,
}

/// Android `InputDevice.MotionRange` axis registered lazily from Kotlin per `device_id`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum MotionAxis {
    X,
    Y,
    Distance,
}

/// Companion-mode touchpad preferences shared between OLED touchpad and captured touchpad paths.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct TouchpadConfig {
    pub sensitivity: f32,
    pub natural_scroll: bool,
    pub three_finger_middle_drag: bool,
}

impl Default for TouchpadConfig {
    fn default() -> Self {
        Self {
            sensitivity: 1.0,
            natural_scroll: true,
            three_finger_middle_drag: false,
        }
    }
}

/// External graphics tablet routing mode active while projecting in companion mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum TabletMode {
    #[default]
    Hybrid,
    PenOnly,
    Off,
}

/// User configuration for the external graphics tablet (`DEV_GRAPHICS_TABLET`, `event5`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct TabletConfig {
    pub mode: TabletMode,
    pub force_proportions: bool,
    pub area_scale: f32,
    pub left_handed: bool,
}

impl Default for TabletConfig {
    fn default() -> Self {
        Self {
            mode: TabletMode::Hybrid,
            force_proportions: true,
            area_scale: 1.0,
            left_handed: false,
        }
    }
}

/// Active stylus tool reported over evdev (`BTN_TOOL_PEN` vs `BTN_TOOL_RUBBER`) and to UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Enum))]
pub enum StylusTool {
    #[default]
    Pen,
    Eraser,
}

/// Live graphics-tablet active area projected onto the phone surface (pixels + physical mm).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct TabletActiveArea {
    pub active: bool,
    pub left_px: f32,
    pub top_px: f32,
    pub right_px: f32,
    pub bottom_px: f32,
    pub width_mm: i32,
    pub height_mm: i32,
    pub force_proportions: bool,
    pub area_scale: f32,
    pub left_handed: bool,
}

/// Live stylus proximity and tip state reported to the overlay halo / status indicator.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct StylusIndicator {
    pub in_proximity: bool,
    pub touching: bool,
    pub tool: StylusTool,
    pub x_px: f32,
    pub y_px: f32,
    pub pressure: f32,
}

/// Per-edge pixel distances measured inward from the display surface bounds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct EdgeInsets {
    pub top: i32,
    pub bottom: i32,
    pub left: i32,
    pub right: i32,
}

/// Android window geometry projected onto the display surface: display-cutout safe insets and
/// system-gesture zones (edge swipes the system may claim), both in surface pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "android-client-runtime", derive(uniffi::Record))]
pub struct SurfaceEdges {
    pub cutout: EdgeInsets,
    pub gestures: EdgeInsets,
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
    SoftKeyboardVisibilityChanged { visible: bool },
    TabletActiveAreaChanged { area: TabletActiveArea },
    StylusIndicatorChanged { indicator: StylusIndicator },
    ExpressMmbChanged { armed: bool },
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
    pub canceled: bool,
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

/// Captured physical touchpad (`SOURCE_TOUCHPAD && !SOURCE_MOUSE_RELATIVE`) sample.
#[derive(Clone, Copy, Debug)]
pub struct CapturedTouchpadSample<'a> {
    pub device_id: i32,
    pub action: i32,
    pub action_index: usize,
    pub time_ms: i64,
    pub points: &'a [TouchPoint],
    pub button_state: i32,
    pub canceled: bool,
}

/// Decoded stylus sample from Android `MotionEvent` (current or historical frame).
#[derive(Clone, Copy, Debug)]
pub struct StylusSample {
    pub device_id: i32,
    pub action: i32,
    pub time_ms: i64,
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
    pub tilt: f32,
    pub orientation: f32,
    pub distance: f32,
    pub button_state: i32,
    pub tool: StylusTool,
    pub canceled: bool,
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
pub const MOTION_ACTION_HOVER_EXIT: i32 = 10;
pub const MOTION_ACTION_BUTTON_PRESS: i32 = 11;
pub const MOTION_ACTION_BUTTON_RELEASE: i32 = 12;

/// Android API 33+ per-pointer cancel flag (`MotionEvent.FLAG_CANCELED`, absent in API 29 NDK).
pub const AMOTION_EVENT_FLAG_CANCELED: i32 = 0x20;

pub const KEY_ACTION_DOWN: i32 = 0;
pub const KEY_ACTION_UP: i32 = 1;

pub const BUTTON_PRIMARY: i32 = 1 << 0;
pub const BUTTON_SECONDARY: i32 = 1 << 1;
pub const BUTTON_TERTIARY: i32 = 1 << 2;
pub const BUTTON_BACK: i32 = 1 << 3;
pub const BUTTON_FORWARD: i32 = 1 << 4;
pub const BUTTON_STYLUS_PRIMARY: i32 = 1 << 5;
pub const BUTTON_STYLUS_SECONDARY: i32 = 1 << 6;

/// Sink receiving encoded `SOCK_SEQPACKET` packets (evdev `0..=5`, IME `0xFE`, geometry `0xFF`).
pub trait PacketSink {
    fn send_packet(&mut self, bytes: &[u8]);
}

/// Sink receiving low-frequency UI feedback events for display client HUD/viewport state.
pub trait UiEventSink {
    fn emit_ui(&mut self, event: DisplayInputEvent);
}
