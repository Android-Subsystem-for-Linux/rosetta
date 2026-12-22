//! Transparent zero-input bottom `zwlr_layer_surface_v1` exclusive-zone reservation for wlroots
//! compositors that omit `zwp_input_popup_surface_v2` cursor reporting (notably Phosh / `phoc`).
//!
//! When active, the compositor natively shrinks maximized application windows above the Android
//! soft keyboard + extra-keys bar (matching Squeekboard's upstream Phosh contract) so editors,
//! browsers, and terminals scroll their active cursor or prompt into view automatically. On
//! compositors that report `text_input_rectangle` (Sway/Hyprland/Labwc) or when usable height
//! would drop below a comfortable threshold (cramped landscape), the zone unmaps and yields to
//! host GPU viewport panning.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result};
use tokio::sync::mpsc;
use wayland_client::protocol::wl_surface;
use wayland_client::{Connection, Dispatch, QueueHandle};
use wayland_protocols::wp::viewporter::client::wp_viewport::WpViewport;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, Anchor, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};

use super::WlState;
use super::cursor_probe::CursorProbe;
use crate::proto::{GuestMessage, make_manual_ime_toggle};
use crate::wl_shm_buf::set_empty_input_region;

const MIN_USABLE_LOGICAL_H: i32 = 260;
const MIN_ZONE_LOGICAL_H: i32 = 16;
const ZONE_CHANGE_HYSTERESIS_PX: i32 = 4;

struct ActiveZone {
    surface: wl_surface::WlSurface,
    viewport: WpViewport,
    layer_surface: ZwlrLayerSurfaceV1,
    requested_h: u32,
}

impl ActiveZone {
    fn destroy(self) {
        self.layer_surface.destroy();
        self.viewport.destroy();
        self.surface.destroy();
    }
}

pub(crate) fn compute_target_height(
    logical_h: i32,
    occluded_frac: f32,
    popup_supported: bool,
) -> u32 {
    if popup_supported || !occluded_frac.is_finite() || occluded_frac <= 1e-4 || logical_h <= 0 {
        return 0;
    }
    let raw = (occluded_frac.clamp(0.0, 0.95) * logical_h as f32).round() as i32;
    if raw < MIN_ZONE_LOGICAL_H || logical_h - raw < MIN_USABLE_LOGICAL_H {
        return 0;
    }
    raw as u32
}

pub(crate) struct ImeZone {
    layer_shell: Option<ZwlrLayerShellV1>,
    occluded_frac: f32,
    active: Option<ActiveZone>,
    reported_reserved: Option<bool>,
    debug: bool,
}

impl ImeZone {
    pub(crate) fn new() -> Self {
        Self {
            layer_shell: None,
            occluded_frac: 0.0,
            active: None,
            reported_reserved: None,
            debug: std::env::var_os("ASL_AGENT_DEBUG").is_some(),
        }
    }

    pub(crate) fn has_layer_shell(&self) -> bool {
        self.layer_shell.is_some()
    }

    pub(crate) fn set_layer_shell(&mut self, shell: ZwlrLayerShellV1) {
        self.layer_shell = Some(shell);
    }

    pub(crate) fn set_occluded_fraction(&mut self, frac: f32) {
        self.occluded_frac = if frac.is_finite() {
            frac.clamp(0.0, 0.95)
        } else {
            0.0
        };
    }

    /// Reconciles the layer-shell exclusive zone against current display geometry, host IME
    /// occlusion, and whether this bridge owns `zwp_input_method_v2` on a compositor without
    /// `zwp_input_popup_surface_v2` cursor reporting.
    /// Returns `Some(reserved)` whenever the reserved state transitions so the host stays synced.
    /// `bottom_reserved` is the logical height the safe-area zone already reserves below the
    /// keyboard; exclusive zones stack, so only the remainder is requested here.
    pub(crate) fn sync(
        &mut self,
        enabled: bool,
        cursor_probe: &CursorProbe,
        output_mgr_size: Option<(i32, i32)>,
        bottom_reserved: u32,
        qh: &QueueHandle<WlState>,
    ) -> Option<bool> {
        let logical_h = cursor_probe
            .resolved_logical_size(output_mgr_size)
            .map_or(0, |(_, h)| h);
        let target_h = if enabled {
            compute_target_height(logical_h, self.occluded_frac, cursor_probe.is_supported())
                .saturating_sub(bottom_reserved)
        } else {
            0
        };
        let target_h = if (target_h as i32) < MIN_ZONE_LOGICAL_H {
            0
        } else {
            target_h
        };

        if target_h == 0 {
            if let Some(zone) = self.active.take() {
                if self.debug {
                    eprintln!("asl-guest-agent: wl_ime unmapping layer-shell IME zone");
                }
                zone.destroy();
            }
        } else if let Some(zone) = self.active.as_mut() {
            if (zone.requested_h as i32 - target_h as i32).abs() >= ZONE_CHANGE_HYSTERESIS_PX {
                zone.layer_surface.set_size(0, target_h);
                zone.layer_surface.set_exclusive_zone(target_h as i32);
                zone.surface.commit();
                zone.requested_h = target_h;
                if self.debug {
                    eprintln!(
                        "asl-guest-agent: wl_ime resized layer-shell IME zone to {target_h}px (logical_h={logical_h})"
                    );
                }
            }
        } else if let (Some(shell), Some(comp), Some(vp_mgr)) = (
            self.layer_shell.as_ref(),
            cursor_probe.compositor(),
            cursor_probe.viewporter(),
        ) {
            let surface = comp.create_surface(qh, ());
            set_empty_input_region(comp, &surface, qh);
            let viewport = vp_mgr.get_viewport(&surface, qh, ());
            let layer_surface = shell.get_layer_surface(
                &surface,
                None,
                Layer::Top,
                "asl-ime-zone".to_owned(),
                qh,
                (),
            );
            layer_surface.set_anchor(Anchor::Bottom | Anchor::Left | Anchor::Right);
            layer_surface.set_size(0, target_h);
            layer_surface.set_exclusive_zone(target_h as i32);
            layer_surface.set_keyboard_interactivity(KeyboardInteractivity::None);
            surface.commit();
            if self.debug {
                eprintln!(
                    "asl-guest-agent: wl_ime mapped layer-shell IME zone {target_h}px (logical_h={logical_h})"
                );
            }
            self.active = Some(ActiveZone {
                surface,
                viewport,
                layer_surface,
                requested_h: target_h,
            });
        }

        let reserved = self.active.is_some();
        if self.reported_reserved != Some(reserved) {
            self.reported_reserved = Some(reserved);
            return Some(reserved);
        }
        None
    }

    fn handle_configure(
        &mut self,
        layer_surface: &ZwlrLayerSurfaceV1,
        serial: u32,
        width: u32,
        height: u32,
        cursor_probe: &mut CursorProbe,
        qh: &QueueHandle<WlState>,
    ) {
        layer_surface.ack_configure(serial);
        let Some(zone) = self.active.as_ref() else {
            return;
        };
        let Some(comp) = cursor_probe.compositor().cloned() else {
            return;
        };
        let Some(buf) = cursor_probe.ensure_transparent_buf(qh) else {
            return;
        };
        let w = if width > 0 { width as i32 } else { 1 };
        let h = if height > 0 {
            height as i32
        } else {
            zone.requested_h.max(1) as i32
        };
        zone.viewport.set_destination(w, h);
        set_empty_input_region(&comp, &zone.surface, qh);
        zone.surface.attach(Some(&buf), 0, 0);
        zone.surface.damage_buffer(0, 0, 1, 1);
        zone.surface.commit();
    }

    fn handle_closed(&mut self) -> Option<bool> {
        if let Some(zone) = self.active.take() {
            zone.destroy();
        }
        if self.reported_reserved != Some(false) {
            self.reported_reserved = Some(false);
            return Some(false);
        }
        None
    }
}

wayland_client::delegate_noop!(WlState: ignore ZwlrLayerShellV1);

impl Dispatch<ZwlrLayerSurfaceV1, ()> for WlState {
    fn event(
        state: &mut Self,
        layer_surface: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_layer_surface_v1::Event::Configure {
                serial,
                width,
                height,
            } => {
                state.ime_zone.handle_configure(
                    layer_surface,
                    serial,
                    width,
                    height,
                    &mut state.cursor_probe,
                    qh,
                );
            }
            zwlr_layer_surface_v1::Event::Closed => {
                if let Some(reserved) = state.ime_zone.handle_closed() {
                    let _ = state
                        .host_tx
                        .send(crate::proto::make_ime_insets_state(reserved));
                }
            }
            _ => {}
        }
    }
}

pub async fn run_phosh_osk0_dbus(host_tx: mpsc::UnboundedSender<GuestMessage>) -> Result<()> {
    struct PhoshOsk {
        host_tx: mpsc::UnboundedSender<GuestMessage>,
        visible: Arc<AtomicBool>,
    }

    #[zbus::interface(name = "sm.puri.OSK0")]
    impl PhoshOsk {
        #[zbus(property)]
        fn visible(&self) -> bool {
            self.visible.load(Ordering::Relaxed)
        }

        fn set_visible(&self, value: bool) {
            self.visible.store(value, Ordering::Relaxed);
            let _ = self.host_tx.send(make_manual_ime_toggle(value));
        }
    }

    let _conn = zbus::connection::Builder::session()
        .name("sm.puri.OSK0")
        .serve_at(
            "/sm/puri/OSK0",
            PhoshOsk {
                host_tx,
                visible: Arc::new(AtomicBool::new(false)),
            },
        )
        .build()
        .await
        .context("connect session bus for sm.puri.OSK0")?;
    std::future::pending::<()>().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_height_reserves_in_portrait_and_yields_in_landscape_or_popup_compositors() {
        // Portrait 540x1200 logical with ~46.5% bottom IME -> reserves 558 logical px (642 usable).
        assert_eq!(compute_target_height(1200, 0.465, false), 558);
        // Cramped landscape 1200x540 logical with 65% bottom IME -> usable 189 < 260 -> yields.
        assert_eq!(compute_target_height(540, 0.65, false), 0);
        // Compositor supporting zwp_input_popup_surface_v2 yields to host GPU viewport panning.
        assert_eq!(compute_target_height(1200, 0.465, true), 0);
        // Closed keyboard yields 0.
        assert_eq!(compute_target_height(1200, 0.0, false), 0);
    }
}
