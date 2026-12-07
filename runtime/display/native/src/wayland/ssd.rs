//! Server-Side Decorations (`zxdg_decoration_manager_v1` 3-state negotiation via Smithay
//! `XdgDecorationHandler`), per-window cached `Native2dStore` titlebar AHB management, and
//! mouse/touch titlebar + 8 dp resize-border interaction.

use std::collections::HashMap;

use smithay::backend::input::TouchSlot;
use smithay::utils::SERIAL_COUNTER;
use smithay::wayland::shell::xdg::{ToplevelSurface, decoration::XdgDecorationHandler};
use wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode;

use crate::bridge::{
    ADATASPACE_SRGB, HdrStaticMetadata, ROSETTA_BLEND_NONE, ROSETTA_BLEND_PREMULTIPLIED,
    ROSETTA_COMPOSE_DEVICE, ROSETTA_TRANSFORM_NONE, RosettaComposeLayer, ShmSource,
};
use crate::pixel::{DRM_FORMAT_ABGR8888, PixelRect};

use super::grab::{self, EDGE_BOTTOM, EDGE_LEFT, EDGE_RIGHT, EDGE_TOP};
use super::input_decode::BTN_LEFT;
use super::layout::{clamp_floating_pos, toplevel_geometry_rect, xdg_surface_geometry};
use super::shell::{self, ShellSurfaceTag, ToplevelId, shell_tag};
use super::ssd_render::{
    SsdButton, SsdFontBank, TitlebarFontConfig, TitlebarRenderParams, render_titlebar_rgba8,
    titlebar_button_at,
};
use super::state::CompositorState;
use super::wm::{
    self, DecorationState, SSD_RESIZE_BORDER, SSD_TITLEBAR_HEIGHT, WindowMode, toplevel_has_ssd,
    toplevel_titlebar_height,
};

const DOUBLE_CLICK_MS: u32 = 400;
const DOUBLE_CLICK_DIST_DP: f64 = 6.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SsdHitPart {
    Button(SsdButton),
    Titlebar,
    ResizeBorder(u32),
}

struct SsdTitlebarCache {
    cb_handle: u32,
    phys_w: i32,
    phys_h: i32,
    title: String,
    active: bool,
    maximized: bool,
    floating: bool,
    hover: SsdButton,
}

#[derive(Default)]
pub struct SsdState {
    fonts: SsdFontBank,
    caches: HashMap<ToplevelId, SsdTitlebarCache>,
    hovered: Option<(ToplevelId, SsdButton)>,
    pressed_button: Option<(ToplevelId, SsdButton)>,
    last_titlebar_click: Option<(ToplevelId, u32, f64, f64)>,
}

impl SsdState {
    pub fn with_fonts(config: TitlebarFontConfig) -> Self {
        Self {
            fonts: SsdFontBank::new(config),
            ..Self::default()
        }
    }

    pub fn is_cb_referenced(&self, cb: u32) -> bool {
        self.caches.values().any(|c| c.cb_handle == cb)
    }

    pub fn take_all_cbs(&mut self) -> Vec<u32> {
        self.caches.drain().map(|(_, c)| c.cb_handle).collect()
    }
}

pub fn cleanup_toplevel(state: &mut CompositorState, tid: ToplevelId) {
    if let Some(cache) = state.ssd.caches.remove(&tid) {
        state.defer_close_cb(cache.cb_handle);
    }
    if state.ssd.hovered.is_some_and(|(t, _)| t == tid) {
        state.ssd.hovered = None;
    }
    if state.ssd.pressed_button.is_some_and(|(t, _)| t == tid) {
        state.ssd.pressed_button = None;
    }
    if state
        .ssd
        .last_titlebar_click
        .is_some_and(|(t, _, _, _)| t == tid)
    {
        state.ssd.last_titlebar_click = None;
    }
}

/// Hit-tests `(lx, ly)` against a toplevel's SSD titlebar and (when floating) invisible 8 dp
/// outer resize border. Caller checks the client surface tree first so client content wins.
pub fn hit_test_window_ssd(
    state: &CompositorState,
    tid: ToplevelId,
    lx: f64,
    ly: f64,
) -> Option<SsdHitPart> {
    let tl = state.shell.toplevels.get(&tid)?;
    if !tl.mapped || tl.minimized || !toplevel_has_ssd(tl) {
        return None;
    }
    let g = toplevel_geometry_rect(state, tid);
    let tb_top = g.y - SSD_TITLEBAR_HEIGHT;
    let tb_bottom = g.y;
    let left = g.x;
    let right = g.x + g.width;
    let bottom = g.y + g.height;

    if lx >= f64::from(left)
        && lx < f64::from(right)
        && ly >= f64::from(tb_top)
        && ly < f64::from(tb_bottom)
    {
        let btn = titlebar_button_at(g.width, lx - f64::from(left), ly - f64::from(tb_top));
        return Some(if btn != SsdButton::None {
            SsdHitPart::Button(btn)
        } else {
            SsdHitPart::Titlebar
        });
    }

    if tl.mode != WindowMode::Floating {
        return None;
    }
    let m = f64::from(SSD_RESIZE_BORDER);
    let outer_l = f64::from(left) - m;
    let outer_r = f64::from(right) + m;
    let outer_t = f64::from(tb_top) - m;
    let outer_b = f64::from(bottom) + m;
    if lx < outer_l || lx >= outer_r || ly < outer_t || ly >= outer_b {
        return None;
    }
    if lx >= f64::from(left)
        && lx < f64::from(right)
        && ly >= f64::from(tb_top)
        && ly < f64::from(bottom)
    {
        return None;
    }
    let mut edges = 0u32;
    if lx < f64::from(left) + m {
        edges |= EDGE_LEFT;
    } else if lx >= f64::from(right) - m {
        edges |= EDGE_RIGHT;
    }
    if ly < f64::from(tb_top) + m {
        edges |= EDGE_TOP;
    } else if ly >= f64::from(bottom) - m {
        edges |= EDGE_BOTTOM;
    }
    (edges != 0).then_some(SsdHitPart::ResizeBorder(edges))
}

pub fn update_hover(state: &mut CompositorState, hit: Option<(ToplevelId, SsdHitPart)>) {
    let next = match hit {
        Some((tid, SsdHitPart::Button(btn))) => Some((tid, btn)),
        _ => None,
    };
    if state.ssd.hovered != next {
        state.ssd.hovered = next;
        state.mark_scene_dirty();
    }
}

pub fn handle_pointer_button(
    state: &mut CompositorState,
    hit: Option<(ToplevelId, SsdHitPart)>,
    button: u32,
    pressed: bool,
    time_ms: u32,
) -> bool {
    if !pressed {
        if button == BTN_LEFT
            && let Some((pressed_tid, pressed_btn)) = state.ssd.pressed_button.take()
        {
            if hit == Some((pressed_tid, SsdHitPart::Button(pressed_btn))) {
                execute_button_action(state, pressed_tid, pressed_btn);
            }
            return true;
        }
        return false;
    }
    let Some((tid, part)) = hit else {
        return false;
    };
    if button != BTN_LEFT {
        shell::focus_toplevel(state, tid);
        return true;
    }
    shell::focus_toplevel(state, tid);
    let (px, py) = (state.seat.pointer_x, state.seat.pointer_y);
    let serial = SERIAL_COUNTER.next_serial();
    match part {
        SsdHitPart::Button(btn) => {
            state.ssd.pressed_button = Some((tid, btn));
        }
        SsdHitPart::Titlebar => {
            let is_double = state.ssd.last_titlebar_click.is_some_and(|(t, ts, x, y)| {
                t == tid
                    && time_ms.wrapping_sub(ts) <= DOUBLE_CLICK_MS
                    && (px - x).hypot(py - y) <= DOUBLE_CLICK_DIST_DP
            });
            if is_double {
                state.ssd.last_titlebar_click = None;
                wm::toggle_maximized(state, tid);
            } else {
                state.ssd.last_titlebar_click = Some((tid, time_ms, px, py));
                grab::start_pointer_move(state, tid, button, px, py, serial);
            }
        }
        SsdHitPart::ResizeBorder(edges) => {
            grab::start_pointer_resize(state, tid, button, edges, px, py, serial);
        }
    }
    true
}

pub fn handle_touch_down(
    state: &mut CompositorState,
    tid: ToplevelId,
    part: SsdHitPart,
    slot: TouchSlot,
    lx: f64,
    ly: f64,
) -> bool {
    shell::focus_toplevel(state, tid);
    let serial = SERIAL_COUNTER.next_serial();
    match part {
        SsdHitPart::Button(btn) => execute_button_action(state, tid, btn),
        SsdHitPart::Titlebar => {
            grab::start_touch_move(state, tid, slot, lx, ly, serial);
        }
        SsdHitPart::ResizeBorder(edges) => {
            grab::start_touch_resize(state, tid, slot, edges, lx, ly, serial);
        }
    }
    true
}

fn execute_button_action(state: &mut CompositorState, tid: ToplevelId, btn: SsdButton) {
    match btn {
        SsdButton::Minimize => wm::set_minimized(state, tid, true),
        SsdButton::Maximize => wm::toggle_maximized(state, tid),
        SsdButton::Close => shell::close_toplevel(state, tid),
        SsdButton::None => {}
    }
}

/// Builds or reuses the single cached `Native2dStore` AHB layer for a toplevel's SSD titlebar.
pub fn build_titlebar_layer(
    state: &mut CompositorState,
    tid: ToplevelId,
    scale: f32,
) -> Option<RosettaComposeLayer> {
    let (title, active, maximized, floating, has_ssd) =
        state.shell.toplevels.get(&tid).map(|t| {
            (
                t.title.clone(),
                t.activated,
                t.mode == WindowMode::Maximized,
                t.mode == WindowMode::Floating,
                toplevel_has_ssd(t),
            )
        })?;
    if !has_ssd {
        if let Some(old) = state.ssd.caches.remove(&tid) {
            state.defer_close_cb(old.cb_handle);
        }
        return None;
    }

    let g = toplevel_geometry_rect(state, tid);
    let dst_left = (g.x as f32 * scale).round() as i32;
    let dst_top = ((g.y - SSD_TITLEBAR_HEIGHT) as f32 * scale).round() as i32;
    let dst_right = ((g.x + g.width) as f32 * scale).round() as i32;
    let dst_bottom = (g.y as f32 * scale).round() as i32;
    let phys_w = (dst_right - dst_left).max(1);
    let phys_h = (dst_bottom - dst_top).max(1);
    let hover = state
        .ssd
        .hovered
        .and_then(|(t, b)| (t == tid).then_some(b))
        .unwrap_or(SsdButton::None);

    let cb_handle = ensure_titlebar_cb(
        state,
        tid,
        TitlebarSpec {
            phys_w,
            phys_h,
            scale,
            title,
            active,
            maximized,
            floating,
            hover,
        },
    )?;

    Some(RosettaComposeLayer {
        cb_handle,
        compose_mode: ROSETTA_COMPOSE_DEVICE,
        dst_left,
        dst_top,
        dst_right,
        dst_bottom,
        src_left: 0.0,
        src_top: 0.0,
        src_right: phys_w as f32,
        src_bottom: phys_h as f32,
        blend_mode: if floating {
            ROSETTA_BLEND_PREMULTIPLIED
        } else {
            ROSETTA_BLEND_NONE
        },
        alpha: 1.0,
        color_r: 0,
        color_g: 0,
        color_b: 0,
        color_a: 255,
        transform: ROSETTA_TRANSFORM_NONE,
        drm_fourcc: DRM_FORMAT_ABGR8888,
        dataspace: ADATASPACE_SRGB,
        hdr_metadata: HdrStaticMetadata::default(),
        damage_rect: None,
        flags: 0,
        acquire_fence: None,
    })
}

struct TitlebarSpec {
    phys_w: i32,
    phys_h: i32,
    scale: f32,
    title: String,
    active: bool,
    maximized: bool,
    floating: bool,
    hover: SsdButton,
}

fn titlebar_matches(c: &SsdTitlebarCache, spec: &TitlebarSpec) -> bool {
    c.phys_w == spec.phys_w
        && c.phys_h == spec.phys_h
        && c.title == spec.title
        && c.active == spec.active
        && c.maximized == spec.maximized
        && c.floating == spec.floating
        && c.hover == spec.hover
}

fn acquire_titlebar_cb(
    state: &mut CompositorState,
    tid: ToplevelId,
    w: i32,
    h: i32,
) -> Option<(u32, bool)> {
    let reuse = state
        .ssd
        .caches
        .get(&tid)
        .filter(|c| c.phys_w == w && c.phys_h == h && !state.is_cb_busy_on_display(c.cb_handle))
        .map(|c| c.cb_handle);
    if let Some(cb) = reuse {
        return Some((cb, true));
    }
    if let Some(old) = state.ssd.caches.remove(&tid) {
        state.defer_close_cb(old.cb_handle);
    }
    let cb = state.backend.create_2d_buffer(w, h, DRM_FORMAT_ABGR8888)?;
    Some((cb, false))
}

fn ensure_titlebar_cb(
    state: &mut CompositorState,
    tid: ToplevelId,
    spec: TitlebarSpec,
) -> Option<u32> {
    if let Some(c) = state.ssd.caches.get(&tid)
        && titlebar_matches(c, &spec)
    {
        return Some(c.cb_handle);
    }
    let pixels = render_titlebar_rgba8(
        &mut state.ssd.fonts,
        &TitlebarRenderParams {
            phys_w: spec.phys_w as u32,
            phys_h: spec.phys_h as u32,
            scale: spec.scale,
            title: &spec.title,
            active: spec.active,
            maximized: spec.maximized,
            floating: spec.floating,
            hover: spec.hover,
        },
    )?;
    let (cb_handle, reused) = acquire_titlebar_cb(state, tid, spec.phys_w, spec.phys_h)?;
    let rect = PixelRect {
        x: 0,
        y: 0,
        width: spec.phys_w as usize,
        height: spec.phys_h as usize,
    };
    if state
        .backend
        .upload_2d_buffer(
            cb_handle,
            rect,
            ShmSource::Slice {
                data: &pixels,
                src_stride: (spec.phys_w as usize) * 4,
            },
        )
        .is_err()
    {
        if !reused {
            state.defer_close_cb(cb_handle);
        }
        return None;
    }
    state.ssd.caches.insert(
        tid,
        SsdTitlebarCache {
            cb_handle,
            phys_w: spec.phys_w,
            phys_h: spec.phys_h,
            title: spec.title,
            active: spec.active,
            maximized: spec.maximized,
            floating: spec.floating,
            hover: spec.hover,
        },
    );
    Some(cb_handle)
}

// ---------------------------------------------------------------------------
// Smithay `XdgDecorationHandler` 3-state negotiation
// ---------------------------------------------------------------------------

fn apply_decoration_state(
    state: &mut CompositorState,
    toplevel: &ToplevelSurface,
    next: DecorationState,
) {
    let Some(ShellSurfaceTag::Toplevel(tid)) = shell_tag(toplevel.wl_surface()) else {
        return;
    };
    let changed = state.shell.toplevels.get_mut(&tid).is_some_and(|tl| {
        let diff = tl.decoration != next;
        tl.decoration = next;
        diff
    });
    if next != DecorationState::ServerSide {
        cleanup_toplevel(state, tid);
    }
    if changed
        && let Some((pos, th, wl_surface)) = state
            .shell
            .toplevels
            .get(&tid)
            .filter(|tl| tl.mode == WindowMode::Floating && tl.placed)
            .map(|tl| {
                (
                    tl.pos,
                    toplevel_titlebar_height(tl),
                    tl.surface.wl_surface().clone(),
                )
            })
    {
        let geom = xdg_surface_geometry(&wl_surface);
        let clamped = clamp_floating_pos(state, pos, (geom.width, geom.height), th);
        if let Some(tl) = state.shell.toplevels.get_mut(&tid) {
            tl.pos = clamped;
        }
    }
    let wire_mode = match next {
        DecorationState::ServerSide => Some(DecorationMode::ServerSide),
        DecorationState::ClientSide => Some(DecorationMode::ClientSide),
        DecorationState::Unbound => None,
    };
    toplevel.with_pending_state(|s| {
        s.decoration_mode = wire_mode;
    });
    if toplevel.is_initial_configure_sent() {
        let activated = state.shell.toplevels.get(&tid).is_some_and(|t| t.activated);
        wm::send_toplevel_configure(state, tid, activated, None, false, None);
    }
    if changed {
        state.mark_scene_dirty();
    }
}

impl XdgDecorationHandler for CompositorState {
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        apply_decoration_state(self, &toplevel, DecorationState::ServerSide);
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        let next = match mode {
            DecorationMode::ClientSide => DecorationState::ClientSide,
            _ => DecorationState::ServerSide,
        };
        apply_decoration_state(self, &toplevel, next);
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        apply_decoration_state(self, &toplevel, DecorationState::ServerSide);
    }

    fn decoration_destroyed(&mut self, toplevel: ToplevelSurface) {
        apply_decoration_state(self, &toplevel, DecorationState::Unbound);
    }
}
