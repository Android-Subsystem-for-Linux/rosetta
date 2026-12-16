//! Child `ASurfaceControl` slot pool and bounded 3D `AHardwareBuffer` cache for `SurfaceControlPresenter`.

use std::collections::HashMap;
use std::ffi::CString;
use std::ptr::NonNull;

use ndk::hardware_buffer_format::HardwareBufferFormat;

use crate::bridge;

use super::MAX_HW_OVERLAY_LAYERS;
use super::ahb_2d::{ARect, HAL_PIXEL_FORMAT_BGRA_8888, OwnedAhb};
use super::egl_shader::ReleaseFenceSlot;
use super::surface_control::SurfaceControlPresenter;
use super::surface_control_api::*;

const MAX_3D_AHB_CACHE: usize = 32;

pub(super) struct BufferSlot {
    pub(super) sc: NonNull<ASurfaceControl>,
    pub(super) in_tree: bool,
    pub(super) current_cb: Option<u32>,
    pub(super) last_geometry: Option<(ARect, ARect, u32)>,
}

pub(super) struct ColorSlot {
    pub(super) sc: NonNull<ASurfaceControl>,
    pub(super) in_tree: bool,
}

pub(super) struct Cached3dAhb {
    pub(super) ahb: OwnedAhb,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) is_non_ndk_bgra: bool,
    pub(super) last_seq: u64,
}

pub(super) fn arect_eq(a: ARect, b: ARect) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

impl SurfaceControlPresenter {
    pub(super) fn resolve_3d_ahb(&mut self, cb_handle: u32, seq: u64) -> Option<&Cached3dAhb> {
        if let Some(entry) = self.ahb_cache.get_mut(&cb_handle) {
            entry.last_seq = seq;
            return self.ahb_cache.get(&cb_handle);
        }
        let ptr = bridge::acquire_ahb(cb_handle)?;
        // SAFETY: `bridge::acquire_ahb` returns one newly acquired `AHardwareBuffer*`.
        let ahb = unsafe { OwnedAhb::from_raw(ptr) };
        let desc = ahb.describe();
        let non_ndk_bgra = HardwareBufferFormat::from(HAL_PIXEL_FORMAT_BGRA_8888);
        if self.ahb_cache.len() >= MAX_3D_AHB_CACHE
            && let Some(oldest_key) = self
                .ahb_cache
                .iter()
                .min_by_key(|(_, v)| v.last_seq)
                .map(|(&k, _)| k)
        {
            self.ahb_cache.remove(&oldest_key);
        }
        self.ahb_cache.insert(
            cb_handle,
            Cached3dAhb {
                ahb,
                width: (desc.width as i32).max(1),
                height: (desc.height as i32).max(1),
                is_non_ndk_bgra: desc.format == non_ndk_bgra,
                last_seq: seq,
            },
        );
        self.ahb_cache.get(&cb_handle)
    }

    pub(super) fn evict_cached_3d(&mut self, handles: &[u32]) {
        for &h in handles {
            self.ahb_cache.remove(&h);
        }
    }

    pub(super) fn ensure_buffer_slot(
        &mut self,
        idx: usize,
        root: NonNull<ASurfaceControl>,
    ) -> Option<&mut BufferSlot> {
        while self.buffer_slots.len() <= idx {
            let n = self.buffer_slots.len();
            let name = CString::new(format!("RosettaLayer-{n}")).ok()?;
            // SAFETY: `root` is a live `ASurfaceControl*` and `name` is NUL-terminated.
            let sc = NonNull::new(unsafe { ASurfaceControl_create(root.as_ptr(), name.as_ptr()) })?;
            self.buffer_slots.push(BufferSlot {
                sc,
                in_tree: true,
                current_cb: None,
                last_geometry: None,
            });
        }
        self.buffer_slots.get_mut(idx)
    }

    pub(super) fn ensure_color_slot(
        &mut self,
        idx: usize,
        root: NonNull<ASurfaceControl>,
    ) -> Option<&mut ColorSlot> {
        while self.color_slots.len() <= idx {
            let n = self.color_slots.len();
            let name = CString::new(format!("RosettaColor-{n}")).ok()?;
            // SAFETY: `root` is a live `ASurfaceControl*` and `name` is NUL-terminated.
            let sc = NonNull::new(unsafe { ASurfaceControl_create(root.as_ptr(), name.as_ptr()) })?;
            self.color_slots.push(ColorSlot { sc, in_tree: true });
        }
        self.color_slots.get_mut(idx)
    }

    pub(super) fn ensure_fallback_slot(
        &mut self,
        root: NonNull<ASurfaceControl>,
    ) -> Option<&mut BufferSlot> {
        if self.fallback_slot.is_none() {
            // SAFETY: `root` is a live `ASurfaceControl*`.
            let sc = NonNull::new(unsafe {
                ASurfaceControl_create(root.as_ptr(), c"RosettaFallback".as_ptr())
            })?;
            self.fallback_slot = Some(BufferSlot {
                sc,
                in_tree: true,
                current_cb: None,
                last_geometry: None,
            });
        }
        self.fallback_slot.as_mut()
    }

    pub(super) fn detach_unused_slots(
        &mut self,
        tx: *mut ASurfaceTransaction,
        used_buf_slots: &[bool; MAX_HW_OVERLAY_LAYERS],
        used_colors: usize,
        keep_fallback: bool,
        replaced_by_sc: &mut HashMap<usize, u32>,
    ) -> Option<(usize, ReleaseFenceSlot)> {
        for (idx, slot) in self.buffer_slots.iter_mut().enumerate() {
            if !used_buf_slots.get(idx).copied().unwrap_or(false) && slot.in_tree {
                // SAFETY: Clearing buffer and reparenting unused child out of tree guarantees
                // immediate AHB drop and release fence delivery in OnComplete.
                unsafe {
                    ASurfaceTransaction_setBuffer(tx, slot.sc.as_ptr(), std::ptr::null_mut(), -1);
                    ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut());
                }
                slot.in_tree = false;
                slot.last_geometry = None;
                if let Some(prev) = slot.current_cb.take() {
                    replaced_by_sc.insert(slot.sc.as_ptr() as usize, prev);
                }
            }
        }
        for slot in self.color_slots.iter_mut().skip(used_colors) {
            if slot.in_tree {
                // SAFETY: Reparenting unused solid-color child out of tree.
                unsafe { ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut()) };
                slot.in_tree = false;
            }
        }
        if !keep_fallback
            && let Some(fb) = self.fallback_slot.as_mut()
            && fb.in_tree
        {
            // SAFETY: Clearing buffer and reparenting fallback slot out of tree when returning to direct overlays.
            unsafe {
                ASurfaceTransaction_setBuffer(tx, fb.sc.as_ptr(), std::ptr::null_mut(), -1);
                ASurfaceTransaction_reparent(tx, fb.sc.as_ptr(), std::ptr::null_mut());
            }
            fb.in_tree = false;
            fb.current_cb = None;
            fb.last_geometry = None;
            return self
                .fallback_release_slot
                .take()
                .map(|slot| (fb.sc.as_ptr() as usize, slot));
        }
        None
    }

    pub(super) fn detach_all_controls(&mut self, root: NonNull<ASurfaceControl>) {
        // SAFETY: Atomically detaching root and all children from the window before release.
        unsafe {
            let tx = ASurfaceTransaction_create();
            if !tx.is_null() {
                for slot in &self.buffer_slots {
                    ASurfaceTransaction_setBuffer(tx, slot.sc.as_ptr(), std::ptr::null_mut(), -1);
                    ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut());
                }
                for slot in &self.color_slots {
                    ASurfaceTransaction_reparent(tx, slot.sc.as_ptr(), std::ptr::null_mut());
                }
                if let Some(fb) = &self.fallback_slot {
                    ASurfaceTransaction_setBuffer(tx, fb.sc.as_ptr(), std::ptr::null_mut(), -1);
                    ASurfaceTransaction_reparent(tx, fb.sc.as_ptr(), std::ptr::null_mut());
                }
                ASurfaceTransaction_reparent(tx, root.as_ptr(), std::ptr::null_mut());
                ASurfaceTransaction_apply(tx);
                ASurfaceTransaction_delete(tx);
            }
            for slot in self.buffer_slots.drain(..) {
                ASurfaceControl_release(slot.sc.as_ptr());
            }
            for slot in self.color_slots.drain(..) {
                ASurfaceControl_release(slot.sc.as_ptr());
            }
            if let Some(fb) = self.fallback_slot.take() {
                ASurfaceControl_release(fb.sc.as_ptr());
            }
            ASurfaceControl_release(root.as_ptr());
        }
    }
}
