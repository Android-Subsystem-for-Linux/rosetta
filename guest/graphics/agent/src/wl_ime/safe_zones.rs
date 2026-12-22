//! Transparent zero-input `zwlr_layer_surface_v1` exclusive zones that keep desktop shells and
//! maximized windows out of the host safe area: the Android display cutout plus the bands where
//! Android system gestures start.
//!
//! Zones live in the `overlay` layer because wlroots and KWin arrange exclusive zones layer by
//! layer starting from `overlay`, so shell panels in the `top` layer (Phosh's status bar and home
//! bar) are placed inside the remaining area instead of under the camera hole or gesture bar.
//! Fullscreen windows ignore exclusive zones and still cover the whole output.

use wayland_client::protocol::wl_surface;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use super::WlState;
use super::cursor_probe::CursorProbe;
use crate::proto::SafeArea;
use crate::wl_shm_buf::set_empty_input_region;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SafeEdge {
    Top,
    Bottom,
    Left,
    Right,
}

impl SafeEdge {
    const ALL: [Self; 4] = [Self::Top, Self::Bottom, Self::Left, Self::Right];

    fn anchor(self) -> Anchor {
        match self {
            Self::Top => Anchor::Top | Anchor::Left | Anchor::Right,
            Self::Bottom => Anchor::Bottom | Anchor::Left | Anchor::Right,
            Self::Left => Anchor::Left | Anchor::Top | Anchor::Bottom,
            Self::Right => Anchor::Right | Anchor::Top | Anchor::Bottom,
        }
    }

    /// Layer-surface size request: the zone thickness along this edge's normal, the other axis
    /// stretched by the compositor (`0`).
    fn size(self, extent: u32) -> (u32, u32) {
        match self {
            Self::Top | Self::Bottom => (0, extent),
            Self::Left | Self::Right => (extent, 0),
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Converts a mode-pixel safe area into logical (surface-local) extents per edge, rounding up so
/// a zone never ends inside the cutout. Orientation follows the mode, so a logical size reported
/// for the previous orientation during a rotation is transposed before use.
pub(crate) fn logical_extents(area: SafeArea, mode: (u32, u32), logical: (i32, i32)) -> [u32; 4] {
    let (mw, mh) = mode;
    if mw == 0 || mh == 0 || logical.0 <= 0 || logical.1 <= 0 {
        return [0; 4];
    }
    let (lw, lh) = if (logical.0 > logical.1) == (mw > mh) {
        (logical.0 as u64, logical.1 as u64)
    } else {
        (logical.1 as u64, logical.0 as u64)
    };
    let scale = |px: u32, logical: u64, mode: u32| {
        (u64::from(px) * logical).div_ceil(u64::from(mode)) as u32
    };
    [
        scale(area.top, lh, mh),
        scale(area.bottom, lh, mh),
        scale(area.left, lw, mw),
        scale(area.right, lw, mw),
    ]
}

struct EdgeZone {
    surface: wl_surface::WlSurface,
    viewport: WpViewport,
    layer_surface: ZwlrLayerSurfaceV1,
    extent: u32,
}

impl EdgeZone {
    fn destroy(self) {
        self.layer_surface.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}

pub(crate) struct SafeZones {
    layer_shell: Option<ZwlrLayerShellV1>,
    area: SafeArea,
    mode: (u32, u32),
    zones: [Option<EdgeZone>; 4],
}

impl SafeZones {
    pub(crate) fn new() -> Self {
        Self {
            layer_shell: None,
            area: SafeArea::default(),
            mode: (0, 0),
            zones: [None, None, None, None],
        }
    }

    pub(crate) fn has_layer_shell(&self) -> bool {
        self.layer_shell.is_some()
    }

    pub(crate) fn set_layer_shell(&mut self, shell: ZwlrLayerShellV1) {
        self.layer_shell = Some(shell);
    }

    pub(crate) fn set_area(&mut self, area: SafeArea) {
        self.area = area;
    }

    pub(crate) fn set_mode(&mut self, width: u32, height: u32) {
        self.mode = (width, height);
    }

    /// Logical height currently reserved along the bottom edge.
    pub(crate) fn bottom_extent(&self) -> u32 {
        self.zones[SafeEdge::Bottom.index()]
            .as_ref()
            .map_or(0, |zone| zone.extent)
    }

    /// Maps, resizes, or unmaps one zone per edge to match the safe area in the current output
    /// geometry.
    pub(crate) fn sync(
        &mut self,
        cursor_probe: &CursorProbe,
        output_mgr_size: Option<(i32, i32)>,
        qh: &QueueHandle<WlState>,
    ) {
        let extents = cursor_probe
            .resolved_logical_size(output_mgr_size)
            .map_or([0; 4], |logical| {
                logical_extents(self.area, self.mode, logical)
            });
        for edge in SafeEdge::ALL {
            let extent = extents[edge.index()];
            let slot = &mut self.zones[edge.index()];
            if extent == 0 {
                if let Some(zone) = slot.take() {
                    zone.destroy();
                }
            } else if let Some(zone) = slot.as_mut() {
                if zone.extent != extent {
                    let (w, h) = edge.size(extent);
                    zone.layer_surface.set_size(w, h);
                    zone.layer_surface.set_exclusive_zone(extent as i32);
                    zone.surface.commit();
                    zone.extent = extent;
                }
            } else {
                *slot = Self::map_zone(self.layer_shell.as_ref(), cursor_probe, edge, extent, qh);
            }
        }
    }

    fn map_zone(
        shell: Option<&ZwlrLayerShellV1>,
        cursor_probe: &CursorProbe,
        edge: SafeEdge,
        extent: u32,
        qh: &QueueHandle<WlState>,
    ) -> Option<EdgeZone> {
        let (shell, comp, vp_mgr) = (
            shell?,
            cursor_probe.compositor()?,
            cursor_probe.viewporter()?,
        );
        let surface = comp.create_surface(qh, ());
        set_empty_input_region(comp, &surface, qh);
        let viewport = vp_mgr.get_viewport(&surface, qh, ());
        let layer_surface = shell.get_layer_surface(
            &surface,
            None,
            Layer::Overlay,
            "asl-safe-area".to_owned(),
            qh,
            edge,
        );
        let (w, h) = edge.size(extent);
        layer_surface.set_anchor(edge.anchor());
        layer_surface.set_size(w, h);
        layer_surface.set_exclusive_zone(extent as i32);
        layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
        surface.commit();
        Some(EdgeZone {
            surface,
            viewport,
            layer_surface,
            extent,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "zwlr_layer_surface_v1.configure fields plus the edge and Wayland state"
    )]
    fn handle_configure(
        &mut self,
        edge: SafeEdge,
        layer_surface: &ZwlrLayerSurfaceV1,
        serial: u32,
        width: u32,
        height: u32,
        cursor_probe: &mut CursorProbe,
        qh: &QueueHandle<WlState>,
    ) {
        layer_surface.ack_configure(serial);
        let Some(zone) = self.zones[edge.index()].as_ref() else {
            return;
        };
        let (Some(comp), Some(buf)) = (
            cursor_probe.compositor().cloned(),
            cursor_probe.ensure_transparent_buf(qh),
        ) else {
            return;
        };
        let w = width.max(1) as i32;
        let h = height.max(1) as i32;
        zone.viewport.set_destination(w, h);
        set_empty_input_region(&comp, &zone.surface, qh);
        zone.surface.attach(Some(&buf), 0, 0);
        zone.surface.damage_buffer(0, 0, 1, 1);
        zone.surface.commit();
    }

    fn handle_closed(&mut self, edge: SafeEdge) {
        if let Some(zone) = self.zones[edge.index()].take() {
            zone.destroy();
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, SafeEdge> for WlState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        edge: &SafeEdge,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                state.safe_zones.handle_configure(
                    *edge,
                    layer_surface,
                    serial,
                    width,
                    height,
                    &mut state.cursor_probe,
                    qh,
                );
            }
            zwlr_layer_surface_v1::Event::Closed => state.safe_zones.handle_closed(*edge),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extents_round_up_and_follow_mode_orientation() {
        let area = SafeArea {
            top: 94,
            bottom: 48,
            left: 0,
            right: 0,
        };
        // 1080x2400 portrait at scale 2.5 -> 432x960 logical; 94 px -> 37.6 -> 38 logical.
        assert_eq!(
            logical_extents(area, (1080, 2400), (432, 960)),
            [38, 20, 0, 0]
        );
        // Rotated mode with the logical size still reported for portrait is transposed.
        let rotated = SafeArea {
            top: 0,
            bottom: 48,
            left: 94,
            right: 0,
        };
        assert_eq!(
            logical_extents(rotated, (2400, 1080), (432, 960)),
            [0, 20, 38, 0]
        );
        assert_eq!(logical_extents(area, (0, 0), (432, 960)), [0; 4]);
    }
}
