//! Shared `zwlr_layer_surface_v1` lifecycle wrapper for transparent zero-input exclusive zones.

use wayland_client::QueueHandle;
use wayland_client::protocol::wl_surface;
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use super::WlState;
use super::cursor_probe::CursorProbe;
use crate::wl_shm_buf::set_empty_input_region;

pub(super) struct LayerZone {
    surface: wl_surface::WlSurface,
    viewport: WpViewport,
    layer_surface: ZwlrLayerSurfaceV1,
    extent: u32,
}

impl LayerZone {
    #[expect(
        clippy::too_many_arguments,
        reason = "zwlr_layer_surface_v1 creation takes shell, layer, namespace, anchor, size, and user data"
    )]
    pub(super) fn map<D>(
        shell: Option<&ZwlrLayerShellV1>,
        cursor_probe: &CursorProbe,
        layer: Layer,
        namespace: &str,
        anchor: Anchor,
        size: (u32, u32),
        extent: u32,
        user_data: D,
        qh: &QueueHandle<WlState>,
    ) -> Option<Self>
    where
        D: Send + Sync + 'static,
        WlState: wayland_client::Dispatch<ZwlrLayerSurfaceV1, D>,
    {
        let (shell, comp, vp_mgr) = (
            shell?,
            cursor_probe.compositor()?,
            cursor_probe.viewporter()?,
        );
        let surface = comp.create_surface(qh, ());
        set_empty_input_region(comp, &surface, qh);
        let viewport = vp_mgr.get_viewport(&surface, qh, ());
        let layer_surface =
            shell.get_layer_surface(&surface, None, layer, namespace.to_owned(), qh, user_data);
        layer_surface.set_anchor(anchor);
        layer_surface.set_size(size.0, size.1);
        layer_surface.set_exclusive_zone(extent as i32);
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        surface.commit();
        Some(Self {
            surface,
            viewport,
            layer_surface,
            extent,
        })
    }

    pub(super) fn extent(&self) -> u32 {
        self.extent
    }

    pub(super) fn resize(&mut self, size: (u32, u32), extent: u32) {
        self.layer_surface.set_size(size.0, size.1);
        self.layer_surface.set_exclusive_zone(extent as i32);
        self.surface.commit();
        self.extent = extent;
    }

    pub(super) fn configure(
        &self,
        width: u32,
        height: u32,
        fallback_size: (i32, i32),
        cursor_probe: &mut CursorProbe,
        qh: &QueueHandle<WlState>,
    ) {
        let (Some(comp), Some(buf)) = (
            cursor_probe.compositor().cloned(),
            cursor_probe.ensure_transparent_buf(qh),
        ) else {
            return;
        };
        let w = if width > 0 {
            width as i32
        } else {
            fallback_size.0
        };
        let h = if height > 0 {
            height as i32
        } else {
            fallback_size.1
        };
        self.viewport.set_destination(w, h);
        set_empty_input_region(&comp, &self.surface, qh);
        self.surface.attach(Some(&buf), 0, 0);
        self.surface.damage_buffer(0, 0, 1, 1);
        self.surface.commit();
    }

    pub(super) fn destroy(self) {
        self.layer_surface.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}
