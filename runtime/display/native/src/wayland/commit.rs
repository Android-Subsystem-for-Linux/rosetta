//! Smithay `CompositorHandler`, `BufferHandler`, and `FractionalScaleHandler` implementations
//! dispatching `wl_shm`, `zwp_linux_dmabuf_v1`, and `wp_single_pixel_buffer_v1` commits into
//! our Android zero-copy data plane.

use std::os::fd::OwnedFd;

use smithay::utils::{Size, Transform};
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{
    BufferAssignment, CompositorClientState, CompositorHandler,
    CompositorState as SmithayCompositorState, Damage, SurfaceAttributes, send_surface_state,
    with_states,
};
use smithay::wayland::fractional_scale::{FractionalScaleHandler, with_fractional_scale};
use smithay::wayland::presentation::PresentationFeedbackCachedState;
use smithay::wayland::single_pixel_buffer::get_single_pixel_buffer;
use smithay::wayland::viewporter::{ViewportCachedState, ensure_viewport_valid};
use wayland_server::{
    Client, Resource,
    protocol::{wl_buffer::WlBuffer, wl_output::Transform as WlTransform, wl_surface::WlSurface},
};

use super::WaylandClientData;
use super::dmabuf::DmabufBufferData;
use super::shm::ShmBufferData;
use super::shm_upload::{apply_shm_buffer, compute_clamped_damage};
use super::state::CompositorState;
use super::surface_state::{
    PendingRelease, SurfaceContent, buffer_logical_size, cleanup_surface_render_state,
    surface_is_mapped, with_render_state, with_render_state_from_data,
};
use super::syncobj::{SyncPoint, SyncobjCachedState};

impl BufferHandler for CompositorState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl FractionalScaleHandler for CompositorState {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let scale = f64::from(self.output.config.scale);
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
        });
    }
}

impl CompositorHandler for CompositorState {
    fn compositor_state(&mut self) -> &mut SmithayCompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<WaylandClientData>()
            .expect("WaylandClientData missing on client")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        let int_scale = self.output.config.integer_scale();
        let frac_scale = f64::from(self.output.config.scale);
        with_states(surface, |states| {
            send_surface_state(surface, states, int_scale, Transform::Normal);
            with_fractional_scale(states, |fs| fs.set_preferred_scale(frac_scale));
        });
        self.live_surfaces.push(surface.clone());
    }

    fn commit(&mut self, surface: &WlSurface) {
        let was_mapped = surface_is_mapped(surface);
        let commit = extract_committed_surface_state(surface);
        self.pending_frame_callbacks.extend(commit.frame_callbacks);
        if commit.buffer.is_some() {
            self.discard_surface_presentation_feedbacks(&surface.id());
        }
        self.queue_presentation_feedbacks(&surface.id(), commit.presentation_feedbacks);

        match commit.buffer {
            None => {
                if let Some(rp) = commit.release_point {
                    rp.signal_immediate();
                }
            }
            Some(BufferAssignment::Removed) => {
                apply_null_buffer(self, surface, commit.release_point);
            }
            Some(BufferAssignment::NewBuffer(wl_buf)) => {
                apply_attached_buffer(
                    self,
                    surface,
                    wl_buf,
                    commit.buffer_scale,
                    commit.buffer_transform,
                    commit.has_viewport,
                    &commit.damage,
                    commit.acquire_fence,
                    commit.release_point,
                );
            }
        }

        let is_mapped = surface_is_mapped(surface);
        if !was_mapped && is_mapped {
            self.output.output.enter(surface);
        } else if was_mapped && !is_mapped {
            self.output.output.leave(surface);
        }

        if !self.is_visible() {
            super::tearing::clear_surface_fifo_barrier(self, surface);
        }

        super::shell::on_surface_committed(self, surface);
        super::seat_ext::refresh_idle_inhibit(self);
        self.mark_scene_dirty();
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        self.live_surfaces.retain(|s| s.id() != surface.id());
        self.discard_surface_presentation_feedbacks(&surface.id());
        self.pending_frame_callbacks
            .retain(wayland_server::Resource::is_alive);
        self.output.output.leave(surface);
        super::syncobj::clear_surface_syncobj(self, surface);
        cleanup_surface_render_state(self, surface);
        super::shell::on_surface_destroyed(self, surface);
        super::seat::on_surface_destroyed(self, surface);
        super::clipboard::on_surface_destroyed(self, surface);
        if let Some(client) = surface.client() {
            let dh = self.dh.clone();
            self.client_compositor_state(&client)
                .blocker_cleared(self, &dh);
        }
        self.mark_scene_dirty();
    }
}

struct ExtractedCommit {
    buffer: Option<BufferAssignment>,
    buffer_scale: i32,
    buffer_transform: WlTransform,
    has_viewport: bool,
    damage: Vec<Damage>,
    frame_callbacks: Vec<wayland_server::protocol::wl_callback::WlCallback>,
    presentation_feedbacks: Vec<smithay::wayland::presentation::PresentationFeedbackCallback>,
    acquire_fence: Option<OwnedFd>,
    release_point: Option<SyncPoint>,
}

fn extract_committed_surface_state(surface: &WlSurface) -> ExtractedCommit {
    with_states(surface, |states| {
        let (buffer, buffer_scale, buffer_transform, damage, frame_callbacks) = {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            let cur = guard.current();
            (
                cur.buffer.take(),
                cur.buffer_scale.max(1),
                cur.buffer_transform,
                std::mem::take(&mut cur.damage),
                std::mem::take(&mut cur.frame_callbacks),
            )
        };
        let vp = *states.cached_state.get::<ViewportCachedState>().current();
        with_render_state_from_data(states, |r| {
            let geometry_changed = r.last_buffer_scale != buffer_scale
                || r.last_buffer_transform != buffer_transform
                || r.last_viewport_src != vp.src
                || r.last_viewport_dst != vp.dst;
            r.last_buffer_scale = buffer_scale;
            r.last_buffer_transform = buffer_transform;
            r.last_viewport_src = vp.src;
            r.last_viewport_dst = vp.dst;
            if geometry_changed {
                r.needs_full_present_damage = true;
                r.pending_present_damage = None;
            }
        });
        let presentation_feedbacks = if states.cached_state.has::<PresentationFeedbackCachedState>()
        {
            std::mem::take(
                &mut states
                    .cached_state
                    .get::<PresentationFeedbackCachedState>()
                    .current()
                    .callbacks,
            )
        } else {
            Vec::new()
        };
        let (acquire_fence, release_point) = if states.cached_state.has::<SyncobjCachedState>() {
            let mut guard = states.cached_state.get::<SyncobjCachedState>();
            let cur = guard.current();
            let fence = cur
                .acquired_sync_fd
                .take()
                .and_then(|slot| slot.lock().unwrap().take());
            (fence, cur.release_point.take())
        } else {
            (None, None)
        };
        ExtractedCommit {
            buffer,
            buffer_scale,
            buffer_transform,
            has_viewport: vp.src.is_some() || vp.dst.is_some(),
            damage,
            frame_callbacks,
            presentation_feedbacks,
            acquire_fence,
            release_point,
        }
    })
}

fn apply_null_buffer(
    state: &mut CompositorState,
    surface: &WlSurface,
    release_point: Option<SyncPoint>,
) {
    if let Some(rp) = release_point {
        rp.signal_immediate();
    }
    let old_release = with_render_state(surface, |r| {
        r.content = SurfaceContent::None;
        r.needs_full_present_damage = true;
        r.pending_present_damage = None;
        r.held_3d_release.take()
    });
    if let Some(rel) = old_release {
        state.release_or_defer_3d_buffer(rel);
    }
    super::seat::on_surface_unmapped(state, surface);
    super::shell::on_surface_unmapped(state, surface);
}

fn send_immediate_release(buffer: WlBuffer, release_point: Option<SyncPoint>) {
    PendingRelease {
        cb_handle: 0,
        buffer,
        release_point,
    }
    .send();
}

#[allow(clippy::too_many_arguments)]
fn apply_attached_buffer(
    state: &mut CompositorState,
    surface: &WlSurface,
    wl_buf: WlBuffer,
    buffer_scale: i32,
    buffer_transform: WlTransform,
    has_viewport: bool,
    damage: &[Damage],
    acquire_fence: Option<OwnedFd>,
    release_point: Option<SyncPoint>,
) {
    if let Some(shm) = wl_buf.data::<ShmBufferData>() {
        let valid = with_states(surface, |states| {
            ensure_viewport_valid(
                states,
                buffer_logical_size(shm.width, shm.height, buffer_scale, buffer_transform),
            )
        });
        if valid {
            apply_shm_buffer(
                state,
                surface,
                shm,
                buffer_scale,
                buffer_transform,
                has_viewport,
                damage,
            );
        }
        // 2D upload completed synchronously into Native2dStore; release client wl_buffer immediately.
        send_immediate_release(wl_buf, release_point);
        return;
    }

    if let Some(dmabuf) = wl_buf.data::<DmabufBufferData>().copied()
        && dmabuf.cb_handle != 0
    {
        let valid = with_states(surface, |states| {
            ensure_viewport_valid(
                states,
                buffer_logical_size(dmabuf.width, dmabuf.height, buffer_scale, buffer_transform),
            )
        });
        if !valid {
            send_immediate_release(wl_buf, release_point);
            return;
        }
        apply_dmabuf_buffer(
            state,
            surface,
            wl_buf,
            dmabuf,
            buffer_scale,
            buffer_transform,
            has_viewport,
            damage,
            acquire_fence,
            release_point,
        );
        return;
    }

    if let Ok(sp) = get_single_pixel_buffer(&wl_buf) {
        let valid = with_states(surface, |states| {
            ensure_viewport_valid(states, Size::from((1, 1)))
        });
        if valid {
            let [r, g, b, a] = sp.rgba8888();
            let replaced = with_render_state(surface, |rs| {
                rs.content = SurfaceContent::SolidColor { r, g, b, a };
                rs.held_3d_release.take()
            });
            if let Some(prev) = replaced {
                state.release_or_defer_3d_buffer(prev);
            }
        }
    }

    send_immediate_release(wl_buf, release_point);
}

#[allow(clippy::too_many_arguments)]
fn apply_dmabuf_buffer(
    state: &mut CompositorState,
    surface: &WlSurface,
    wl_buf: WlBuffer,
    dmabuf: DmabufBufferData,
    buffer_scale: i32,
    buffer_transform: WlTransform,
    has_viewport: bool,
    damage: &[Damage],
    acquire_fence: Option<OwnedFd>,
    release_point: Option<SyncPoint>,
) {
    let replaced = with_render_state(surface, |r| {
        let same_dims = matches!(
            r.content,
            SurfaceContent::Texture {
                buf_width,
                buf_height,
                y_invert,
                ..
            } if buf_width == dmabuf.width
                && buf_height == dmabuf.height
                && y_invert == dmabuf.y_invert
        );
        let partial = same_dims
            .then(|| {
                compute_clamped_damage(
                    dmabuf.width,
                    dmabuf.height,
                    buffer_scale,
                    buffer_transform,
                    has_viewport,
                    damage,
                )
            })
            .flatten();
        if let Some(dmg) = partial
            && !r.needs_full_present_damage
        {
            r.pending_present_damage =
                Some(r.pending_present_damage.map_or(dmg, |prev| prev.union(dmg)));
        } else {
            r.needs_full_present_damage = true;
            r.pending_present_damage = None;
        }
        r.content = SurfaceContent::Texture {
            cb_handle: dmabuf.cb_handle,
            buf_width: dmabuf.width,
            buf_height: dmabuf.height,
            drm_fourcc: dmabuf.drm_fourcc,
            y_invert: dmabuf.y_invert,
            acquire_fence,
        };
        r.held_3d_release.replace(PendingRelease {
            cb_handle: dmabuf.cb_handle,
            buffer: wl_buf,
            release_point,
        })
    });
    if let Some(prev) = replaced {
        state.release_or_defer_3d_buffer(prev);
    }
}
