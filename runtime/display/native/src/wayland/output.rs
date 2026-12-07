//! `wl_output` v4 (`ASL-1`), `zxdg_output_manager_v1` v3, and `wp_presentation` v2
//! backed by Smithay's `Output`, `OutputManagerState`, and `PresentationState`.

use std::time::Duration;

use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::utils::Transform;
use smithay::wayland::output::{OutputHandler, OutputManagerState};
use smithay::wayland::presentation::{PresentationFeedbackCallback, PresentationState, Refresh};
use wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind as PresentationKind;
use wayland_server::{DisplayHandle, Resource, backend::GlobalId, protocol::wl_output::WlOutput};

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

    fn smithay_mode(self) -> Mode {
        Mode {
            size: (self.width as i32, self.height as i32).into(),
            refresh: self.refresh_mhz as i32,
        }
    }
}

pub struct OutputState {
    pub config: DisplayConfig,
    pub output: Output,
    _output_global: GlobalId,
    _output_manager: OutputManagerState,
    _presentation: PresentationState,
}

impl OutputState {
    pub fn new(dh: &DisplayHandle, initial: DisplayConfig) -> Self {
        let cfg = initial.sanitized();
        let (phys_w_mm, phys_h_mm) = cfg.effective_phys_mm();
        let output = Output::new(
            OUTPUT_NAME.to_string(),
            PhysicalProperties {
                size: (phys_w_mm, phys_h_mm).into(),
                subpixel: Subpixel::Unknown,
                make: OUTPUT_MAKE.to_string(),
                model: OUTPUT_MODEL.to_string(),
                serial_number: String::new(),
            },
        );
        let mode = cfg.smithay_mode();
        output.set_preferred(mode);
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(Scale::Fractional(f64::from(cfg.scale))),
            Some((0, 0).into()),
        );
        let output_global = output.create_global::<CompositorState>(dh);
        let output_manager = OutputManagerState::new_with_xdg_output::<CompositorState>(dh);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let clock_id = libc::CLOCK_MONOTONIC as u32;
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let clock_id = libc::CLOCK_MONOTONIC;
        let presentation = PresentationState::new::<CompositorState>(dh, clock_id);

        Self {
            config: cfg,
            output,
            _output_global: output_global,
            _output_manager: output_manager,
            _presentation: presentation,
        }
    }

    pub fn broadcast_config(&mut self, cfg: DisplayConfig) {
        let next = cfg.sanitized();
        let old_mode = self.output.current_mode();
        let new_mode = next.smithay_mode();
        let (phys_w_mm, phys_h_mm) = next.effective_phys_mm();
        let scale_changed = (self.config.scale - next.scale).abs() > f32::EPSILON;
        self.config = next;

        self.output.set_physical_size((phys_w_mm, phys_h_mm).into());
        if old_mode != Some(new_mode) {
            self.output.set_preferred(new_mode);
            self.output.change_current_state(
                Some(new_mode),
                None,
                Some(Scale::Fractional(f64::from(next.scale))),
                None,
            );
            if let Some(old) = old_mode {
                self.output.delete_mode(old);
            }
        } else if scale_changed {
            self.output.change_current_state(
                None,
                None,
                Some(Scale::Fractional(f64::from(next.scale))),
                None,
            );
        }
    }

    pub fn send_presentation_presented(
        &self,
        feedbacks: Vec<PresentationFeedbackCallback>,
        vsync_time_ns: u64,
        seq: u64,
    ) {
        let time = Duration::from_nanos(vsync_time_ns);
        let refresh = Refresh::fixed(Duration::from_nanos(u64::from(
            self.config.refresh_period_ns(),
        )));
        let flags = PresentationKind::Vsync | PresentationKind::HwClock;
        for fb in feedbacks {
            fb.presented(&self.output, time, refresh, seq, flags);
        }
    }

    pub fn send_presentation_discarded(feedbacks: Vec<PresentationFeedbackCallback>) {
        for fb in feedbacks {
            fb.discarded();
        }
    }
}

impl OutputHandler for CompositorState {
    fn output_bound(&mut self, _output: Output, wl_output: WlOutput) {
        if let Some(client) = wl_output.client() {
            super::foreign_toplevel::on_client_bound_output(self, &client.id(), &wl_output);
        }
    }
}
