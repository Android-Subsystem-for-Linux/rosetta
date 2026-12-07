//! `zwp_text_input_manager_v3` / `zwp_text_input_v3` state machine with per-object
//! `commit_serial` tracking and bidirectional Android IME bridging.

use std::collections::HashMap;

use wayland_protocols::wp::text_input::zv3::server::{
    zwp_text_input_manager_v3::{self, ZwpTextInputManagerV3},
    zwp_text_input_v3::{self, ZwpTextInputV3},
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
};

use super::layout::surface_origin;
use super::state::CompositorState;
use super::surface::{IRect, SurfaceId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TextInputId(pub u64);

pub struct TextInputData {
    pub client_id: ClientId,
    pub resource: ZwpTextInputV3,
    pub enabled: bool,
    pub pending_enable: Option<bool>,
    pub cursor_rect: IRect,
    pub pending_cursor_rect: Option<IRect>,
    /// Incremented on every `zwp_text_input_v3.commit`; echoed verbatim in `done(serial)`.
    pub commit_serial: u32,
}

#[derive(Default)]
pub struct ImeState {
    pub objects: HashMap<TextInputId, TextInputData>,
    pub focused_surface: Option<SurfaceId>,
    last_reported: (bool, i32, i32, i32, i32),
}

pub fn set_focus(state: &mut CompositorState, next: Option<SurfaceId>) {
    if state.ime.focused_surface == next {
        return;
    }
    let old = state.ime.focused_surface.take();
    if let Some(old_sid) = old
        && let Some(old_surf) = state.surfaces.get(&old_sid)
    {
        let old_client = old_surf.client_id.clone();
        let old_res = old_surf.resource.clone();
        for ti in state.ime.objects.values_mut() {
            if ti.client_id == old_client && ti.resource.is_alive() {
                ti.resource.leave(&old_res);
                ti.enabled = false;
                ti.pending_enable = None;
            }
        }
    }
    state.ime.focused_surface = next;
    if let Some(new_sid) = next
        && let Some(new_surf) = state.surfaces.get(&new_sid)
    {
        let new_client = new_surf.client_id.clone();
        let new_res = new_surf.resource.clone();
        for ti in state.ime.objects.values() {
            if ti.client_id == new_client && ti.resource.is_alive() {
                ti.resource.enter(&new_res);
            }
        }
    }
    sync_ime_report(state);
}

pub fn on_surface_destroyed(state: &mut CompositorState, sid: SurfaceId) {
    if state.ime.focused_surface == Some(sid) {
        set_focus(state, None);
    }
}

pub fn cleanup_client(state: &mut CompositorState, client_id: &ClientId) {
    state.ime.objects.retain(|_, ti| &ti.client_id != client_id);
    if let Some(sid) = state.ime.focused_surface
        && state
            .surfaces
            .get(&sid)
            .is_none_or(|s| &s.client_id == client_id)
    {
        state.ime.focused_surface = None;
    }
    sync_ime_report(state);
}

pub fn handle_ime_commit(
    state: &mut CompositorState,
    preedit_text: String,
    commit_text: String,
    clear_preedit: bool,
    delete_before: i32,
    delete_after: i32,
) {
    let Some(sid) = state.ime.focused_surface else {
        return;
    };
    let Some(client_id) = state.surfaces.get(&sid).map(|s| s.client_id.clone()) else {
        return;
    };
    let Some(ti) = state
        .ime
        .objects
        .values()
        .find(|t| t.client_id == client_id && t.enabled && t.resource.is_alive())
    else {
        return;
    };

    if delete_before > 0 || delete_after > 0 {
        ti.resource
            .delete_surrounding_text(delete_before.max(0) as u32, delete_after.max(0) as u32);
    }
    if clear_preedit || preedit_text.is_empty() {
        ti.resource.preedit_string(None, 0, 0);
    } else {
        let len = preedit_text.len().min(i32::MAX as usize) as i32;
        ti.resource.preedit_string(Some(preedit_text), len, len);
    }
    if !commit_text.is_empty() {
        ti.resource.commit_string(Some(commit_text));
    }
    ti.resource.done(ti.commit_serial);
}

fn sync_ime_report(state: &mut CompositorState) {
    let report = match state.ime.focused_surface {
        Some(sid) => {
            let client_id = state.surfaces.get(&sid).map(|s| s.client_id.clone());
            let active_ti = client_id.and_then(|cid| {
                state
                    .ime
                    .objects
                    .values()
                    .find(|t| t.client_id == cid && t.enabled && t.resource.is_alive())
            });
            if let Some(ti) = active_ti {
                let (ox, oy) = surface_origin(state, sid);
                let scale = state.output.config.scale;
                let r = ti.cursor_rect;
                (
                    true,
                    ((ox + r.x) as f32 * scale).round() as i32,
                    ((oy + r.y) as f32 * scale).round() as i32,
                    (r.width.max(1) as f32 * scale).round() as i32,
                    (r.height.max(1) as f32 * scale).round() as i32,
                )
            } else {
                (false, 0, 0, 0, 0)
            }
        }
        None => (false, 0, 0, 0, 0),
    };
    if report != state.ime.last_reported {
        state.ime.last_reported = report;
        state
            .events
            .on_ime_state(report.0, report.1, report.2, report.3, report.4);
    }
}

// ---------------------------------------------------------------------------
// Dispatch implementations
// ---------------------------------------------------------------------------

impl GlobalDispatch<ZwpTextInputManagerV3, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<ZwpTextInputManagerV3>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwpTextInputManagerV3, ()> for CompositorState {
    fn request(
        state: &mut Self,
        client: &Client,
        _resource: &ZwpTextInputManagerV3,
        request: zwp_text_input_manager_v3::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let zwp_text_input_manager_v3::Request::GetTextInput { id, .. } = request {
            let tid = TextInputId(state.alloc_id());
            let res = data_init.init(id, tid);
            if let Some(sid) = state.ime.focused_surface
                && let Some(surf) = state.surfaces.get(&sid)
                && surf.client_id == client.id()
            {
                res.enter(&surf.resource);
            }
            state.ime.objects.insert(
                tid,
                TextInputData {
                    client_id: client.id(),
                    resource: res,
                    enabled: false,
                    pending_enable: None,
                    cursor_rect: IRect::default(),
                    pending_cursor_rect: None,
                    commit_serial: 0,
                },
            );
        }
    }
}

impl Dispatch<ZwpTextInputV3, TextInputId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        _resource: &ZwpTextInputV3,
        request: zwp_text_input_v3::Request,
        tid: &TextInputId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(ti) = state.ime.objects.get_mut(tid) else {
            return;
        };
        match request {
            zwp_text_input_v3::Request::Enable => {
                ti.pending_enable = Some(true);
            }
            zwp_text_input_v3::Request::Disable => {
                ti.pending_enable = Some(false);
            }
            zwp_text_input_v3::Request::SetCursorRectangle {
                x,
                y,
                width,
                height,
            } => {
                ti.pending_cursor_rect = Some(IRect {
                    x,
                    y,
                    width,
                    height,
                });
            }
            zwp_text_input_v3::Request::Commit => {
                ti.commit_serial = ti.commit_serial.wrapping_add(1);
                if let Some(en) = ti.pending_enable.take() {
                    ti.enabled = en;
                }
                if let Some(rect) = ti.pending_cursor_rect.take() {
                    ti.cursor_rect = rect;
                }
                sync_ime_report(state);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client: ClientId,
        _resource: &ZwpTextInputV3,
        tid: &TextInputId,
    ) {
        state.ime.objects.remove(tid);
        sync_ime_report(state);
    }
}
