//! Transparent full-screen `zwp_input_popup_surface_v2` cursor probe for wlroots compositors
//! (`phoc`/Phosh, Sway, Labwc, Hyprland).
//!
//! Wayland's `zwp_input_method_v2` only reports cursor bounds relative to an input-method popup
//! (`text_input_rectangle`). Sizing a zero-input transparent popup to the full output logical
//! dimensions via `wp_viewporter` forces the compositor to constrain the popup origin to `(0, 0)`,
//! turning `text_input_rectangle` into global output-space cursor coordinates without modifying the
//! compositor or proxying client sockets.

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_output, wl_region, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::viewporter::client::{
    wp_viewport::WpViewport, wp_viewporter::WpViewporter,
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_misc::zwp_input_method_v2::client::{
    zwp_input_method_v2::ZwpInputMethodV2,
    zwp_input_popup_surface_v2::{self, ZwpInputPopupSurfaceV2},
};

use super::WlState;
use crate::proto::CursorRect;
use crate::wl_shm_buf::{create_transparent_1x1_buffer, set_empty_input_region};

struct ActivePopup {
    surface: wl_surface::WlSurface,
    viewport: WpViewport,
    popup: ZwpInputPopupSurfaceV2,
    width: i32,
    height: i32,
}

impl ActivePopup {
    fn destroy(self) {
        self.popup.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}

pub(crate) struct CursorProbe {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    viewporter: Option<WpViewporter>,
    output: Option<wl_output::WlOutput>,
    xdg_output_mgr: Option<ZxdgOutputManagerV1>,
    xdg_output: Option<ZxdgOutputV1>,
    xdg_logical_size: Option<(i32, i32)>,
    fallback_logical_size: Option<(i32, i32)>,
    transparent_buf: Option<wl_buffer::WlBuffer>,
    active_popup: Option<ActivePopup>,
    saw_text_input_rect: bool,
    pub(crate) cursor: Option<CursorRect>,
    debug: bool,
}

impl CursorProbe {
    pub(crate) fn new() -> Self {
        Self {
            compositor: None,
            shm: None,
            viewporter: None,
            output: None,
            xdg_output_mgr: None,
            xdg_output: None,
            xdg_logical_size: None,
            fallback_logical_size: None,
            transparent_buf: None,
            active_popup: None,
            saw_text_input_rect: false,
            cursor: None,
            debug: std::env::var_os("ASL_AGENT_DEBUG").is_some(),
        }
    }

    pub(crate) fn set_compositor(&mut self, comp: wl_compositor::WlCompositor) {
        self.compositor = Some(comp);
    }

    pub(crate) fn set_shm(&mut self, shm: wl_shm::WlShm) {
        self.shm = Some(shm);
    }

    pub(crate) fn set_viewporter(&mut self, vp: WpViewporter) {
        self.viewporter = Some(vp);
    }

    pub(crate) fn set_output(&mut self, output: wl_output::WlOutput, qh: &QueueHandle<WlState>) {
        self.output = Some(output);
        self.try_bind_xdg_output(qh);
    }

    pub(crate) fn set_xdg_output_mgr(
        &mut self,
        mgr: ZxdgOutputManagerV1,
        qh: &QueueHandle<WlState>,
    ) {
        self.xdg_output_mgr = Some(mgr);
        self.try_bind_xdg_output(qh);
    }

    pub(crate) fn set_fallback_display_config(&mut self, width: u32, height: u32, scale: f32) {
        let s = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let lw = (width as f32 / s).round() as i32;
        let lh = (height as f32 / s).round() as i32;
        if lw > 0 && lh > 0 {
            self.fallback_logical_size = Some((lw, lh));
        }
    }

    pub(crate) fn has_compositor(&self) -> bool {
        self.compositor.is_some()
    }

    pub(crate) fn has_shm(&self) -> bool {
        self.shm.is_some()
    }

    pub(crate) fn has_viewporter(&self) -> bool {
        self.viewporter.is_some()
    }

    pub(crate) fn has_output(&self) -> bool {
        self.output.is_some()
    }

    pub(crate) fn has_xdg_output_mgr(&self) -> bool {
        self.xdg_output_mgr.is_some()
    }

    pub(crate) fn is_supported(&self) -> bool {
        self.saw_text_input_rect
    }

    pub(crate) fn compositor(&self) -> Option<&wl_compositor::WlCompositor> {
        self.compositor.as_ref()
    }

    pub(crate) fn viewporter(&self) -> Option<&WpViewporter> {
        self.viewporter.as_ref()
    }

    pub(crate) fn ensure_transparent_buf(
        &mut self,
        qh: &QueueHandle<WlState>,
    ) -> Option<wl_buffer::WlBuffer> {
        if self.transparent_buf.is_none()
            && let Some(shm) = self.shm.as_ref()
        {
            self.transparent_buf = create_transparent_1x1_buffer(shm, qh);
        }
        self.transparent_buf.clone()
    }

    fn try_bind_xdg_output(&mut self, qh: &QueueHandle<WlState>) {
        if self.xdg_output.is_some() {
            return;
        }
        if let (Some(mgr), Some(out)) = (self.xdg_output_mgr.as_ref(), self.output.as_ref()) {
            self.xdg_output = Some(mgr.get_xdg_output(out, qh, ()));
        }
    }

    pub(crate) fn resolved_logical_size(
        &self,
        output_mgr_size: Option<(i32, i32)>,
    ) -> Option<(i32, i32)> {
        self.xdg_logical_size
            .or(output_mgr_size)
            .or(self.fallback_logical_size)
    }

    /// Synchronizes the transparent popup probe with the current `zwp_input_method_v2` activation
    /// state and output logical geometry.
    pub(crate) fn sync(
        &mut self,
        active: bool,
        im: Option<&ZwpInputMethodV2>,
        output_mgr_size: Option<(i32, i32)>,
        qh: &QueueHandle<WlState>,
    ) {
        if !active {
            self.teardown();
            return;
        }
        let Some(im) = im else {
            self.teardown();
            return;
        };
        let Some((lw, lh)) = self.resolved_logical_size(output_mgr_size) else {
            return;
        };
        if let Some(existing) = self.active_popup.as_mut() {
            if existing.width != lw || existing.height != lh {
                existing.viewport.set_destination(lw, lh);
                existing.surface.commit();
                existing.width = lw;
                existing.height = lh;
            }
            return;
        }
        let (Some(comp), Some(shm), Some(vp_mgr)) = (
            self.compositor.as_ref(),
            self.shm.as_ref(),
            self.viewporter.as_ref(),
        ) else {
            return;
        };
        if self.transparent_buf.is_none() {
            self.transparent_buf = create_transparent_1x1_buffer(shm, qh);
        }
        let Some(buf) = self.transparent_buf.as_ref() else {
            return;
        };

        let surface = comp.create_surface(qh, ());
        set_empty_input_region(comp, &surface, qh);
        let viewport = vp_mgr.get_viewport(&surface, qh, ());
        viewport.set_destination(lw, lh);
        let popup = im.get_input_popup_surface(&surface, qh, ());
        surface.attach(Some(buf), 0, 0);
        surface.commit();

        self.active_popup = Some(ActivePopup {
            surface,
            viewport,
            popup,
            width: lw,
            height: lh,
        });
    }

    pub(crate) fn teardown(&mut self) {
        if let Some(popup) = self.active_popup.take() {
            popup.destroy();
        }
        self.cursor = None;
    }

    fn handle_text_input_rect(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        output_mgr_size: Option<(i32, i32)>,
    ) -> bool {
        self.saw_text_input_rect = true;
        let Some((lw, lh)) = self.resolved_logical_size(output_mgr_size) else {
            return false;
        };
        if self.debug {
            eprintln!(
                "asl-guest-agent: wl_ime text_input_rectangle=({x},{y},{width},{height}) logical=({lw},{lh})"
            );
        }
        let next = CursorRect::from_display_coords(x, y, width, height, lw, lh);
        if next.map(CursorRect::quantize) == self.cursor.map(CursorRect::quantize) {
            return false;
        }
        self.cursor = next;
        true
    }
}

wayland_client::delegate_noop!(WlState: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(WlState: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(WlState: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(WlState: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(WlState: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(WlState: ignore wl_region::WlRegion);
wayland_client::delegate_noop!(WlState: ignore wl_output::WlOutput);
wayland_client::delegate_noop!(WlState: ignore WpViewporter);
wayland_client::delegate_noop!(WlState: ignore WpViewport);
wayland_client::delegate_noop!(WlState: ignore ZxdgOutputManagerV1);

impl Dispatch<ZxdgOutputV1, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let zxdg_output_v1::Event::LogicalSize { width, height } = event
            && width > 0
            && height > 0
        {
            state.cursor_probe.xdg_logical_size = Some((width, height));
            state.sync_cursor_probe(qh);
        }
    }
}

impl Dispatch<ZwpInputPopupSurfaceV2, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ZwpInputPopupSurfaceV2,
        event: zwp_input_popup_surface_v2::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let zwp_input_popup_surface_v2::Event::TextInputRectangle {
            x,
            y,
            width,
            height,
        } = event
        {
            let om_size = state.output.logical_size();
            let changed = state
                .cursor_probe
                .handle_text_input_rect(x, y, width, height, om_size);
            state.sync_ime_zone(qh);
            if changed && state.active {
                state.report_ime_state_if_changed();
            }
        }
    }
}
