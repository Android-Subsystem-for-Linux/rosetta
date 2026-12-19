//! Standard Wayland `zwlr_output_manager_v1` client for in-place display mode and scale updates
//! on wlroots compositors (`phoc`/Phosh, Sway, Labwc). Applying rotation/resize and HiDPI scale
//! via `zwlr_output_manager_v1` keeps the virtual `DSI-1` connector alive continuously instead of
//! forcing a DRM link-status disconnect that tears down Phosh's sole built-in monitor.

use std::collections::HashMap;

use tokio::sync::mpsc;
use wayland_client::protocol::wl_output;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_configuration_head_v1::ZwlrOutputConfigurationHeadV1,
    zwlr_output_configuration_v1::{self, ZwlrOutputConfigurationV1},
    zwlr_output_head_v1::{self, ZwlrOutputHeadV1},
    zwlr_output_manager_v1::{self, ZwlrOutputManagerV1},
    zwlr_output_mode_v1::{self, ZwlrOutputModeV1},
};

use crate::proto::{DisplayConfig, GuestMessage, make_output_manager_state};
use crate::wl_ime::WlState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DesiredConfig {
    width: u32,
    height: u32,
    refresh_mhz: u32,
    /// Scale quantized to 1/120 increments matching `wp_fractional_scale_v1` and phoc's
    /// `adjust_frac_scale`.
    scale_120: u32,
}

impl DesiredConfig {
    fn from_proto(cfg: &DisplayConfig) -> Self {
        let scale = if cfg.scale.is_finite() && cfg.scale > 0.0 {
            f64::from(cfg.scale.clamp(0.5, 8.0))
        } else {
            1.0
        };
        let scale_120 = (scale * 120.0).round().max(60.0) as u32;
        Self {
            width: cfg.width.max(1),
            height: cfg.height.max(1),
            refresh_mhz: cfg.refresh_mhz.max(1_000),
            scale_120,
        }
    }

    fn scale_f64(self) -> f64 {
        f64::from(self.scale_120) / 120.0
    }
}

struct HeadInfo {
    proxy: ZwlrOutputHeadV1,
    name: String,
    enabled: bool,
    current_mode_id: Option<u32>,
    transform: wl_output::Transform,
    scale: f64,
    mode_ids: Vec<u32>,
}

struct ModeInfo {
    proxy: ZwlrOutputModeV1,
    head_id: u32,
    width: i32,
    height: i32,
    refresh_mhz: i32,
}

pub(crate) struct OutputManager {
    host_tx: mpsc::UnboundedSender<GuestMessage>,
    manager: Option<ZwlrOutputManagerV1>,
    heads: HashMap<u32, HeadInfo>,
    modes: HashMap<u32, ModeInfo>,
    serial: Option<u32>,
    in_flight: Option<(ZwlrOutputConfigurationV1, DesiredConfig)>,
    desired: Option<DesiredConfig>,
    last_settled: Option<DesiredConfig>,
}

impl OutputManager {
    pub(crate) fn new(host_tx: mpsc::UnboundedSender<GuestMessage>) -> Self {
        Self {
            host_tx,
            manager: None,
            heads: HashMap::new(),
            modes: HashMap::new(),
            serial: None,
            in_flight: None,
            desired: None,
            last_settled: None,
        }
    }

    pub(crate) fn is_bound(&self) -> bool {
        self.manager.is_some()
    }

    /// Returns the primary output's current logical dimensions `(width, height)` in compositor
    /// coordinates, accounting for output scale and 90/270-degree transforms.
    pub(crate) fn logical_size(&self) -> Option<(i32, i32)> {
        let primary_id = self.pick_primary_head_id()?;
        let head = self.heads.get(&primary_id)?;
        let mode_id = head.current_mode_id?;
        let mode = self.modes.get(&mode_id)?;
        if mode.width <= 0 || mode.height <= 0 {
            return None;
        }
        let scale = if head.scale > 0.0 { head.scale } else { 1.0 };
        let (pw, ph) = match head.transform {
            wl_output::Transform::_90
            | wl_output::Transform::_270
            | wl_output::Transform::Flipped90
            | wl_output::Transform::Flipped270 => (mode.height, mode.width),
            _ => (mode.width, mode.height),
        };
        let lw = (f64::from(pw) / scale).round() as i32;
        let lh = (f64::from(ph) / scale).round() as i32;
        (lw > 0 && lh > 0).then_some((lw, lh))
    }

    pub(crate) fn bind(&mut self, mgr: ZwlrOutputManagerV1) {
        self.manager = Some(mgr);
        let _ = self.host_tx.send(make_output_manager_state(true));
    }

    pub(crate) fn set_desired(&mut self, cfg: &DisplayConfig, qh: &QueueHandle<WlState>) {
        let next = DesiredConfig::from_proto(cfg);
        if self.desired != Some(next) {
            self.desired = Some(next);
            self.last_settled = None;
        }
        self.maybe_apply(qh);
    }

    fn pick_primary_head_id(&self) -> Option<u32> {
        if let Some((&id, _)) = self
            .heads
            .iter()
            .find(|(_, h)| h.name.starts_with("DSI-") || h.name.starts_with("Virtual-"))
        {
            return Some(id);
        }
        self.heads.keys().copied().min()
    }

    fn head_matches(&self, head: &HeadInfo, desired: DesiredConfig) -> bool {
        if !head.enabled || head.transform != wl_output::Transform::Normal {
            return false;
        }
        if (head.scale - desired.scale_f64()).abs() > 0.02 {
            return false;
        }
        let Some(cur_mode_id) = head.current_mode_id else {
            return false;
        };
        let Some(mode) = self.modes.get(&cur_mode_id) else {
            return false;
        };
        mode.width == desired.width as i32 && mode.height == desired.height as i32
    }

    fn find_matching_mode(&self, head: &HeadInfo, desired: DesiredConfig) -> Option<&ModeInfo> {
        let target_w = desired.width as i32;
        let target_h = desired.height as i32;
        let target_r = desired.refresh_mhz as i32;
        head.mode_ids
            .iter()
            .filter_map(|id| self.modes.get(id))
            .filter(|m| m.width == target_w && m.height == target_h)
            .min_by_key(|m| (m.refresh_mhz - target_r).abs())
    }

    fn maybe_apply(&mut self, qh: &QueueHandle<WlState>) {
        let (Some(mgr), Some(serial), Some(desired)) =
            (self.manager.as_ref(), self.serial, self.desired)
        else {
            return;
        };
        if self.in_flight.is_some() || self.heads.is_empty() {
            return;
        }
        let Some(primary_id) = self.pick_primary_head_id() else {
            return;
        };
        let Some(primary) = self.heads.get(&primary_id) else {
            return;
        };
        if self.last_settled == Some(desired) {
            return;
        }
        if self.head_matches(primary, desired) {
            self.last_settled = Some(desired);
            return;
        }

        let config = mgr.create_configuration(serial, qh, ());
        for (&head_id, head) in &self.heads {
            if head_id == primary_id {
                let ch = config.enable_head(&head.proxy, qh, ());
                if let Some(mode) = self.find_matching_mode(head, desired) {
                    ch.set_mode(&mode.proxy);
                } else {
                    ch.set_custom_mode(
                        desired.width as i32,
                        desired.height as i32,
                        desired.refresh_mhz as i32,
                    );
                }
                ch.set_position(0, 0);
                ch.set_transform(wl_output::Transform::Normal);
                ch.set_scale(desired.scale_f64());
            } else if head.enabled {
                let _ = config.enable_head(&head.proxy, qh, ());
            } else {
                config.disable_head(&head.proxy);
            }
        }
        config.apply();
        self.in_flight = Some((config, desired));
    }
}

impl Dispatch<ZwlrOutputManagerV1, ()> for WlState {
    fn event(
        state: &mut Self,
        _: &ZwlrOutputManagerV1,
        event: zwlr_output_manager_v1::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_output_manager_v1::Event::Head { head } => {
                let id = head.id().protocol_id();
                state.output.heads.insert(
                    id,
                    HeadInfo {
                        proxy: head,
                        name: String::new(),
                        enabled: false,
                        current_mode_id: None,
                        transform: wl_output::Transform::Normal,
                        scale: 1.0,
                        mode_ids: Vec::new(),
                    },
                );
            }
            zwlr_output_manager_v1::Event::Done { serial } => {
                state.output.serial = Some(serial);
                state.output.maybe_apply(qh);
                state.sync_cursor_probe(qh);
            }
            zwlr_output_manager_v1::Event::Finished => {
                state.output.manager = None;
                state.output.heads.clear();
                state.output.modes.clear();
                state.output.serial = None;
                state.output.in_flight = None;
                let _ = state.output.host_tx.send(make_output_manager_state(false));
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(WlState, ZwlrOutputManagerV1, [
        zwlr_output_manager_v1::EVT_HEAD_OPCODE => (ZwlrOutputHeadV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputHeadV1, ()> for WlState {
    fn event(
        state: &mut Self,
        head: &ZwlrOutputHeadV1,
        event: zwlr_output_head_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let head_id = head.id().protocol_id();
        match event {
            zwlr_output_head_v1::Event::Name { name } => {
                if let Some(h) = state.output.heads.get_mut(&head_id) {
                    h.name = name;
                }
            }
            zwlr_output_head_v1::Event::Mode { mode } => {
                let mode_id = mode.id().protocol_id();
                state.output.modes.insert(
                    mode_id,
                    ModeInfo {
                        proxy: mode,
                        head_id,
                        width: 0,
                        height: 0,
                        refresh_mhz: 0,
                    },
                );
                if let Some(h) = state.output.heads.get_mut(&head_id) {
                    h.mode_ids.push(mode_id);
                }
            }
            zwlr_output_head_v1::Event::Enabled { enabled } => {
                if let Some(h) = state.output.heads.get_mut(&head_id) {
                    h.enabled = enabled != 0;
                    if !h.enabled {
                        h.current_mode_id = None;
                    }
                }
            }
            zwlr_output_head_v1::Event::CurrentMode { mode } => {
                if let Some(h) = state.output.heads.get_mut(&head_id) {
                    h.current_mode_id = Some(mode.id().protocol_id());
                }
            }
            zwlr_output_head_v1::Event::Transform { transform } => {
                if let Some(h) = state.output.heads.get_mut(&head_id)
                    && let WEnum::Value(t) = transform
                {
                    h.transform = t;
                }
            }
            zwlr_output_head_v1::Event::Scale { scale } => {
                if let Some(h) = state.output.heads.get_mut(&head_id) {
                    h.scale = scale;
                }
            }
            zwlr_output_head_v1::Event::Finished => {
                if let Some(removed) = state.output.heads.remove(&head_id) {
                    for mid in removed.mode_ids {
                        state.output.modes.remove(&mid);
                    }
                }
                if head.version() >= 3 {
                    head.release();
                }
            }
            _ => {}
        }
    }

    wayland_client::event_created_child!(WlState, ZwlrOutputHeadV1, [
        zwlr_output_head_v1::EVT_MODE_OPCODE => (ZwlrOutputModeV1, ()),
    ]);
}

impl Dispatch<ZwlrOutputModeV1, ()> for WlState {
    fn event(
        state: &mut Self,
        mode: &ZwlrOutputModeV1,
        event: zwlr_output_mode_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let mode_id = mode.id().protocol_id();
        match event {
            zwlr_output_mode_v1::Event::Size { width, height } => {
                if let Some(m) = state.output.modes.get_mut(&mode_id) {
                    m.width = width;
                    m.height = height;
                }
            }
            zwlr_output_mode_v1::Event::Refresh { refresh } => {
                if let Some(m) = state.output.modes.get_mut(&mode_id) {
                    m.refresh_mhz = refresh;
                }
            }
            zwlr_output_mode_v1::Event::Finished => {
                if let Some(removed) = state.output.modes.remove(&mode_id)
                    && let Some(h) = state.output.heads.get_mut(&removed.head_id)
                {
                    h.mode_ids.retain(|&id| id != mode_id);
                    if h.current_mode_id == Some(mode_id) {
                        h.current_mode_id = None;
                    }
                }
                if mode.version() >= 3 {
                    mode.release();
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ZwlrOutputConfigurationV1, ()> for WlState {
    fn event(
        state: &mut Self,
        config: &ZwlrOutputConfigurationV1,
        event: zwlr_output_configuration_v1::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let finished = state.output.in_flight.take();
        config.destroy();
        match event {
            zwlr_output_configuration_v1::Event::Succeeded
            | zwlr_output_configuration_v1::Event::Failed => {
                if let Some((_, applied)) = finished {
                    state.output.last_settled = Some(applied);
                }
                // Apply any newer display config that arrived while this apply was in flight.
                state.output.maybe_apply(qh);
            }
            zwlr_output_configuration_v1::Event::Cancelled => {
                // Outdated serial; wait for the next `zwlr_output_manager_v1.done` to retry.
                state.output.last_settled = None;
            }
            _ => {}
        }
    }
}

wayland_client::delegate_noop!(WlState: ignore ZwlrOutputConfigurationHeadV1);
