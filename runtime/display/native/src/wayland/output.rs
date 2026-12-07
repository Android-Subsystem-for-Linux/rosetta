//! `wl_output` v4 (`ASL-1`), `zxdg_output_manager_v1` v3, and `wp_presentation` v1.

use wayland_protocols::wp::presentation_time::server::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, Kind as PresentationKind, WpPresentationFeedback},
};
use wayland_protocols::xdg::xdg_output::zv1::server::{
    zxdg_output_manager_v1::{self, ZxdgOutputManagerV1},
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::wl_output::{self, Mode, Subpixel, Transform, WlOutput},
};

use super::state::CompositorState;

pub const OUTPUT_NAME: &str = "ASL-1";
pub const OUTPUT_MAKE: &str = "ASL";
pub const OUTPUT_MODEL: &str = "ASL Virtual Display";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayConfig {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
    pub scale: f32,
    pub phys_width_mm: u32,
    pub phys_height_mm: u32,
}

impl Default for DisplayConfig {
    fn default() -> Self {
        Self {
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale: 1.0,
            phys_width_mm: 0,
            phys_height_mm: 0,
        }
    }
}

impl DisplayConfig {
    pub fn sanitized(self) -> Self {
        Self {
            width: self.width.max(1),
            height: self.height.max(1),
            refresh_mhz: self.refresh_mhz.max(1_000),
            scale: if self.scale.is_finite() && self.scale > 0.0 {
                self.scale.clamp(0.5, 4.0)
            } else {
                1.0
            },
            phys_width_mm: self.phys_width_mm,
            phys_height_mm: self.phys_height_mm,
        }
    }

    pub fn effective_phys_mm(self) -> (i32, i32) {
        let w = if self.phys_width_mm > 0 {
            self.phys_width_mm as i32
        } else {
            ((self.width as f32) * 25.4 / 96.0).round().max(1.0) as i32
        };
        let h = if self.phys_height_mm > 0 {
            self.phys_height_mm as i32
        } else {
            ((self.height as f32) * 25.4 / 96.0).round().max(1.0) as i32
        };
        (w, h)
    }

    pub fn integer_scale(self) -> i32 {
        self.scale.ceil().max(1.0) as i32
    }

    pub fn fractional_scale_120(self) -> u32 {
        (self.scale * 120.0).round().clamp(60.0, 480.0) as u32
    }

    pub fn logical_width(self) -> i32 {
        (self.width as f32 / self.scale).round().max(1.0) as i32
    }

    pub fn logical_height(self) -> i32 {
        (self.height as f32 / self.scale).round().max(1.0) as i32
    }

    pub fn refresh_period_ns(self) -> u32 {
        let hz = (self.refresh_mhz as f64) / 1_000.0;
        if hz > 0.0 {
            (1_000_000_000.0 / hz).round() as u32
        } else {
            16_666_667
        }
    }
}

pub struct OutputState {
    pub config: DisplayConfig,
    pub outputs: Vec<WlOutput>,
    pub xdg_outputs: Vec<(ZxdgOutputV1, WlOutput)>,
}

impl OutputState {
    pub fn new(initial: DisplayConfig) -> Self {
        Self {
            config: initial.sanitized(),
            outputs: Vec::new(),
            xdg_outputs: Vec::new(),
        }
    }

    pub fn send_output_info(&self, output: &WlOutput) {
        let cfg = self.config;
        let (phys_w_mm, phys_h_mm) = cfg.effective_phys_mm();
        output.geometry(
            0,
            0,
            phys_w_mm,
            phys_h_mm,
            Subpixel::Unknown,
            OUTPUT_MAKE.to_string(),
            OUTPUT_MODEL.to_string(),
            Transform::Normal,
        );
        output.mode(
            Mode::Current | Mode::Preferred,
            cfg.width as i32,
            cfg.height as i32,
            cfg.refresh_mhz as i32,
        );
        if output.version() >= 2 {
            output.scale(cfg.integer_scale());
        }
        if output.version() >= 4 {
            output.name(OUTPUT_NAME.to_string());
            output.description(OUTPUT_MODEL.to_string());
        }
        if output.version() >= 2 {
            output.done();
        }
    }

    pub fn send_xdg_output_info(&self, xdg_out: &ZxdgOutputV1, wl_out: &WlOutput) {
        let cfg = self.config;
        xdg_out.logical_position(0, 0);
        xdg_out.logical_size(cfg.logical_width(), cfg.logical_height());
        if xdg_out.version() >= 2 {
            xdg_out.name(OUTPUT_NAME.to_string());
            xdg_out.description(OUTPUT_MODEL.to_string());
        }
        if xdg_out.version() < 3 {
            xdg_out.done();
        } else if wl_out.version() >= 2 {
            wl_out.done();
        }
    }

    pub fn broadcast_config(&mut self, cfg: DisplayConfig) {
        self.config = cfg.sanitized();
        self.outputs.retain(|o| o.is_alive());
        self.xdg_outputs.retain(|(x, _)| x.is_alive());
        for (xdg_out, wl_out) in &self.xdg_outputs {
            let lw = self.config.logical_width();
            let lh = self.config.logical_height();
            xdg_out.logical_position(0, 0);
            xdg_out.logical_size(lw, lh);
            if xdg_out.version() < 3 {
                xdg_out.done();
            } else if wl_out.version() >= 2 {
                // `wl_output.done` below closes the atomic update.
            }
        }
        for output in &self.outputs {
            self.send_output_info(output);
        }
    }

    pub fn send_presentation_presented(
        &self,
        feedbacks: Vec<WpPresentationFeedback>,
        vsync_time_ns: u64,
        seq: u64,
    ) {
        let sec = vsync_time_ns / 1_000_000_000;
        let nsec = (vsync_time_ns % 1_000_000_000) as u32;
        let tv_sec_hi = (sec >> 32) as u32;
        let tv_sec_lo = (sec & 0xffff_ffff) as u32;
        let seq_hi = (seq >> 32) as u32;
        let seq_lo = (seq & 0xffff_ffff) as u32;
        let refresh = self.config.refresh_period_ns();
        let flags = PresentationKind::Vsync | PresentationKind::HwClock;

        for fb in feedbacks {
            if !fb.is_alive() {
                continue;
            }
            if let Some(client) = fb.client()
                && let Some(out) = self
                    .outputs
                    .iter()
                    .find(|o| o.client() == Some(client.clone()))
            {
                fb.sync_output(out);
            }
            fb.presented(tv_sec_hi, tv_sec_lo, nsec, refresh, seq_hi, seq_lo, flags);
        }
    }

    pub fn send_presentation_discarded(feedbacks: Vec<WpPresentationFeedback>) {
        for fb in feedbacks {
            if fb.is_alive() {
                fb.discarded();
            }
        }
    }

    pub fn cleanup_client(&mut self, client_id: &ClientId) {
        self.outputs
            .retain(|o| o.client().is_some_and(|c| &c.id() != client_id));
        self.xdg_outputs
            .retain(|(x, _)| x.client().is_some_and(|c| &c.id() != client_id));
    }
}

impl GlobalDispatch<WlOutput, ()> for CompositorState {
    fn bind(
        state: &mut Self,
        _dh: &DisplayHandle,
        client: &Client,
        resource: New<WlOutput>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let output = data_init.init(resource, ());
        state.output.send_output_info(&output);
        super::foreign_toplevel::on_client_bound_output(state, &client.id(), &output);
        state.output.outputs.push(output);
    }
}

impl Dispatch<WlOutput, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlOutput,
        request: wl_output::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let wl_output::Request::Release = request else {
            return;
        };
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &WlOutput, _data: &()) {
        state.output.outputs.retain(|o| o != resource);
    }
}

impl GlobalDispatch<ZxdgOutputManagerV1, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZxdgOutputManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZxdgOutputManagerV1, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZxdgOutputManagerV1,
        request: zxdg_output_manager_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zxdg_output_manager_v1::Request::GetXdgOutput { id, output } = request {
            let xdg_out = data_init.init(id, ());
            state.output.send_xdg_output_info(&xdg_out, &output);
            state.output.xdg_outputs.push((xdg_out, output));
        }
    }
}

impl Dispatch<ZxdgOutputV1, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &ZxdgOutputV1,
        _request: zxdg_output_v1::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, resource: &ZxdgOutputV1, _data: &()) {
        state.output.xdg_outputs.retain(|(x, _)| x != resource);
    }
}

impl GlobalDispatch<WpPresentation, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WpPresentation>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let pres = data_init.init(resource, ());
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let clock = libc::CLOCK_MONOTONIC as u32;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let clock = libc::CLOCK_MONOTONIC;
        pres.clock_id(clock);
    }
}

impl Dispatch<WpPresentation, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &WpPresentation,
        request: wp_presentation::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wp_presentation::Request::Feedback { surface, callback } = request {
            let fb = data_init.init(callback, ());
            if let Some(sid) = super::surface::surface_id(&surface)
                && let Some(surf) = state.surfaces.get_mut(&sid)
            {
                surf.pending.presentation_feedbacks.push(fb);
            } else {
                fb.discarded();
            }
        }
    }
}

impl Dispatch<WpPresentationFeedback, ()> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WpPresentationFeedback,
        _request: wp_presentation_feedback::Request,
        _data: &(),
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }
}
