//! Canonical `dev.asl.DisplayAgent1` P2P D-Bus contract between host `AgentBridge`
//! (`runtime/display/rust/server`) and guest `asl-guest-agent` (`guest/graphics/agent`).

#![expect(
    clippy::too_many_arguments,
    reason = "D-Bus dev.asl.DisplayAgent1.ReportImeState wire signature and generated DisplayAgentProxy"
)]

use zbus::object_server::SignalEmitter;

/// Default guest-visible path of the host `AgentBridge` Unix socket.
pub const DEFAULT_AGENT_SOCKET: &str = "/mnt/asl/run/display/agent";
pub const DISPLAY_AGENT_OBJECT_PATH: &str = "/dev/asl/DisplayAgent";
pub const DISPLAY_AGENT_INTERFACE_NAME: &str = "dev.asl.DisplayAgent1";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImeState {
    pub active: bool,
    pub cursor_x: f32,
    pub cursor_y: f32,
    pub cursor_w: f32,
    pub cursor_h: f32,
    pub content_purpose: u32,
    pub content_hint: u32,
    pub has_cursor_rect: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardPayload {
    pub mime_type: String,
    pub data: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImeUpdate {
    pub preedit_text: String,
    pub commit_text: String,
    pub clear_preedit: bool,
    pub delete_before_utf16: u32,
    pub delete_after_utf16: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DisplayConfig {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub scale: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ImeOcclusion {
    pub bottom_fraction: f32,
}

/// Host safe area in display-mode pixels measured inward from each output edge: the display
/// cutout plus the bands where Android system gestures start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SafeArea {
    pub top: u32,
    pub bottom: u32,
    pub left: u32,
    pub right: u32,
}

/// Cached host state returned by `GetInitialState` so a (re)connecting agent starts in sync.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct InitialState {
    pub display_config: Option<DisplayConfig>,
    pub ime_occlusion: f32,
    pub safe_area: SafeArea,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GuestMessage {
    ImeState(ImeState),
    ClipboardChanged(ClipboardPayload),
    IdleInhibit(bool),
    ManualImeToggle(bool),
    OutputManagerState(bool),
    ImeInsetsState(bool),
    SafeAreaSupport(bool),
}

#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    ImeUpdate(ImeUpdate),
    ClipboardSet(ClipboardPayload),
    DisplayConfig(DisplayConfig),
    ImeOcclusion(ImeOcclusion),
    SafeArea(SafeArea),
}

#[async_trait::async_trait]
pub trait DisplayAgentService: Send + Sync + 'static {
    async fn get_initial_state(&self) -> InitialState;
    async fn report_ime_state(
        &self,
        active: bool,
        cursor_x: f64,
        cursor_y: f64,
        cursor_w: f64,
        cursor_h: f64,
        content_purpose: u32,
        content_hint: u32,
        has_cursor_rect: bool,
    );
    async fn report_clipboard(&self, mime_type: String, data: Vec<u8>);
    async fn set_idle_inhibit(&self, inhibited: bool);
    async fn toggle_manual_ime(&self, show: bool);
    async fn report_output_manager(&self, active: bool);
    async fn report_ime_insets(&self, reserved: bool);
    async fn report_safe_area_support(&self, supported: bool);
}

/// Thin `zbus` interface adapter delegating to [`DisplayAgentService`].
/// Also generates [`DisplayAgentProxy`] consumed directly by `asl-guest-agent`.
pub mod wire {
    use super::*;

    crate::define_service_interface!(DisplayAgentInterface => DisplayAgentService);

    #[zbus::interface(
        name = "dev.asl.DisplayAgent1",
        proxy(
            default_service = "dev.asl.DisplayAgent1",
            default_path = "/dev/asl/DisplayAgent",
            async_name = "DisplayAgentProxy",
        )
    )]
    impl DisplayAgentInterface {
        #[zbus(out_args(
            "has_display_config",
            "width",
            "height",
            "refresh_mhz",
            "scale",
            "ime_occlusion",
            "safe_top",
            "safe_bottom",
            "safe_left",
            "safe_right"
        ))]
        async fn get_initial_state(&self) -> (bool, u32, u32, u32, f64, f64, u32, u32, u32, u32) {
            let st = self.svc().get_initial_state().await;
            // `super::` because the generated proxy declares a `DisplayConfig` signal type here.
            let cfg = st.display_config.unwrap_or(super::DisplayConfig {
                width: 0,
                height: 0,
                refresh_mhz: 0,
                scale: 1.0,
            });
            (
                st.display_config.is_some(),
                cfg.width,
                cfg.height,
                cfg.refresh_mhz,
                f64::from(cfg.scale),
                f64::from(st.ime_occlusion),
                st.safe_area.top,
                st.safe_area.bottom,
                st.safe_area.left,
                st.safe_area.right,
            )
        }

        async fn report_ime_state(
            &self,
            active: bool,
            cursor_x: f64,
            cursor_y: f64,
            cursor_w: f64,
            cursor_h: f64,
            content_purpose: u32,
            content_hint: u32,
            has_cursor_rect: bool,
        ) {
            self.svc()
                .report_ime_state(
                    active,
                    cursor_x,
                    cursor_y,
                    cursor_w,
                    cursor_h,
                    content_purpose,
                    content_hint,
                    has_cursor_rect,
                )
                .await;
        }

        async fn report_clipboard(&self, mime_type: String, data: Vec<u8>) {
            self.svc().report_clipboard(mime_type, data).await;
        }

        async fn set_idle_inhibit(&self, inhibited: bool) {
            self.svc().set_idle_inhibit(inhibited).await;
        }

        async fn toggle_manual_ime(&self, show: bool) {
            self.svc().toggle_manual_ime(show).await;
        }

        async fn report_output_manager(&self, active: bool) {
            self.svc().report_output_manager(active).await;
        }

        async fn report_ime_insets(&self, reserved: bool) {
            self.svc().report_ime_insets(reserved).await;
        }

        async fn report_safe_area_support(&self, supported: bool) {
            self.svc().report_safe_area_support(supported).await;
        }

        #[zbus(signal)]
        pub async fn ime_update(
            emitter: &SignalEmitter<'_>,
            preedit_text: String,
            commit_text: String,
            clear_preedit: bool,
            delete_before_utf16: u32,
            delete_after_utf16: u32,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub async fn clipboard_set(
            emitter: &SignalEmitter<'_>,
            mime_type: String,
            data: Vec<u8>,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub async fn display_config(
            emitter: &SignalEmitter<'_>,
            width: u32,
            height: u32,
            refresh_mhz: u32,
            scale: f64,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub async fn ime_occlusion(
            emitter: &SignalEmitter<'_>,
            bottom_fraction: f64,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub async fn safe_area(
            emitter: &SignalEmitter<'_>,
            top: u32,
            bottom: u32,
            left: u32,
            right: u32,
        ) -> zbus::Result<()>;
    }
}

pub use wire::{DisplayAgentInterface, DisplayAgentProxy};
