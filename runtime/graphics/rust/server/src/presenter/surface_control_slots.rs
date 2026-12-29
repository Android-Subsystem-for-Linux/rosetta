//! Child `ASurfaceControl` slot pool and bounded 3D `AHardwareBuffer` cache for `SurfaceControlPresenter`.

use std::collections::HashMap;
use std::ffi::CString;
use std::ptr::NonNull;

use asl_ndk_compat::ahb::OwnedAhb;
use log::error;

use crate::bridge;
use crate::imported_ahb::ExternalLeasePin;

use super::MAX_HW_OVERLAY_LAYERS;
use super::ahb_2d::{ARect, HAL_PIXEL_FORMAT_BGRA_8888};
use super::egl_shader::ReleaseFenceSlot;
use super::surface_control::SurfaceControlPresenter;
use super::surface_control_api::*;

const MAX_3D_AHB_CACHE: usize = 32;

pub(super) struct BufferSlot {
    pub(super) sc: NonNull<ASurfaceControl>,
    in_tree: bool,
    current_cb: Option<(u32, u64)>,
    current_lease: Option<ExternalLeasePin>,
    last_geometry: Option<(ARect, ARect)>,
}

impl BufferSlot {
    /// Reattaches this slot under `root` when detached, returning whether it was already in tree.
    pub(super) fn ensure_in_tree(
        &mut self,
        tx: &SurfaceTransaction,
        root: NonNull<ASurfaceControl>,
    ) -> bool {
        let was_in_tree = self.in_tree;
        if !self.in_tree {
            // SAFETY: Reattaching pooled child slot under live `root`.
            unsafe {
                ASurfaceTransaction_reparent(tx.as_ptr(), self.sc.as_ptr(), root.as_ptr());
            }
            self.in_tree = true;
        }
        was_in_tree
    }

    /// Binds a direct overlay layer to this slot, recording any displaced external lease in
    /// `replaced_by_sc`, and returns whether buffer-space partial damage remains valid.
    pub(super) fn bind_layer(
        &mut self,
        tx: &SurfaceTransaction,
        root: NonNull<ASurfaceControl>,
        next_key: (u32, u64),
        lease_pin: Option<ExternalLeasePin>,
        geom: (ARect, ARect),
        replaced_by_sc: &mut HashMap<usize, ExternalLeasePin>,
    ) -> bool {
        let was_in_tree = self.ensure_in_tree(tx, root);
        let prev_cb = self.current_cb.replace(next_key);
        let prev_lease = std::mem::replace(&mut self.current_lease, lease_pin);
        if let Some(pin) = prev_cb.filter(|&prev| prev != next_key).and(prev_lease) {
            replaced_by_sc.insert(self.sc.as_ptr() as usize, pin);
        }
        let can_partial_damage = was_in_tree
            && prev_cb.is_some()
            && self
                .last_geometry
                .is_some_and(|(s, d)| arect_eq(s, geom.0) && arect_eq(d, geom.1));
        self.last_geometry = Some(geom);
        can_partial_damage
    }
}

pub(super) struct Cached3dAhb {
    pub(super) ahb: OwnedAhb,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) is_non_ndk_bgra: bool,
    pub(super) last_seq: u64,
}

fn arect_eq(a: ARect, b: ARect) -> bool {
    a.left == b.left && a.top == b.top && a.right == b.right && a.bottom == b.bottom
}

/// Clears any attached buffer on `sc` and reparents it out of the layer tree within `tx`.
///
/// # Safety
/// `sc` must be a live `ASurfaceControl*`.
unsafe fn detach_slot_in_tx(tx: &SurfaceTransaction, sc: *mut ASurfaceControl) {
    // SAFETY: Caller guarantees `sc` is live; null buffer and parent detach `sc` atomically.
    unsafe {
        ASurfaceTransaction_setBuffer(tx.as_ptr(), sc, std::ptr::null_mut(), -1);
        ASurfaceTransaction_reparent(tx.as_ptr(), sc, std::ptr::null_mut());
    }
}

impl SurfaceControlPresenter {
    pub(super) fn resolve_3d_ahb(&mut self, cb_handle: u32, seq: u64) -> Option<&Cached3dAhb> {
        if let Some(entry) = self.ahb_cache.get_mut(&cb_handle) {
            entry.last_seq = seq;
            return self.ahb_cache.get(&cb_handle);
        }
        let ptr = bridge::acquire_ahb(cb_handle)?;
        // SAFETY: `bridge::acquire_ahb` returns one newly acquired `AHardwareBuffer*`.
        let ahb = unsafe { OwnedAhb::from_raw(ptr.cast()) };
        let desc = ahb.describe();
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
                is_non_ndk_bgra: desc.format == HAL_PIXEL_FORMAT_BGRA_8888 as u32,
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

    pub(super) fn acquire_buffer_slot(
        &mut self,
        plane_id: u32,
        root: NonNull<ASurfaceControl>,
        used: &mut [bool; MAX_HW_OVERLAY_LAYERS],
    ) -> Option<&mut BufferSlot> {
        let preferred = (plane_id as usize).min(MAX_HW_OVERLAY_LAYERS - 1);
        let idx = if !used[preferred] {
            preferred
        } else {
            used.iter().position(|&u| !u)?
        };
        while self.buffer_slots.len() <= idx {
            let n = self.buffer_slots.len();
            let name = CString::new(format!("AslLayer-{n}")).ok()?;
            // SAFETY: `root` is a live `ASurfaceControl*` and `name` is NUL-terminated.
            let Some(sc) =
                NonNull::new(unsafe { ASurfaceControl_create(root.as_ptr(), name.as_ptr()) })
            else {
                error!("ASurfaceControl_create failed for buffer slot {idx}");
                return None;
            };
            self.buffer_slots.push(BufferSlot {
                sc,
                in_tree: true,
                current_cb: None,
                current_lease: None,
                last_geometry: None,
            });
        }
        used[idx] = true;
        self.buffer_slots.get_mut(idx)
    }

    pub(super) fn ensure_fallback_slot(
        &mut self,
        root: NonNull<ASurfaceControl>,
    ) -> Option<&mut BufferSlot> {
        if self.fallback_slot.is_none() {
            // SAFETY: `root` is a live `ASurfaceControl*`.
            let sc = NonNull::new(unsafe {
                ASurfaceControl_create(root.as_ptr(), c"AslFallback".as_ptr())
            })?;
            self.fallback_slot = Some(BufferSlot {
                sc,
                in_tree: true,
                current_cb: None,
                current_lease: None,
                last_geometry: None,
            });
        }
        self.fallback_slot.as_mut()
    }

    pub(super) fn detach_unused_slots(
        &mut self,
        tx: &SurfaceTransaction,
        used_buf_slots: &[bool; MAX_HW_OVERLAY_LAYERS],
        keep_fallback: bool,
        replaced_by_sc: &mut HashMap<usize, ExternalLeasePin>,
    ) -> Option<(usize, ReleaseFenceSlot)> {
        for (idx, slot) in self.buffer_slots.iter_mut().enumerate() {
            if !used_buf_slots.get(idx).copied().unwrap_or(false) && slot.in_tree {
                // SAFETY: `slot.sc` is live; detaching guarantees AHB drop and release fence delivery.
                unsafe { detach_slot_in_tx(tx, slot.sc.as_ptr()) };
                slot.in_tree = false;
                slot.last_geometry = None;
                let prev_lease = slot.current_lease.take();
                if slot.current_cb.take().is_some()
                    && let Some(pin) = prev_lease
                {
                    replaced_by_sc.insert(slot.sc.as_ptr() as usize, pin);
                }
            }
        }
        if !keep_fallback
            && let Some(fb) = self.fallback_slot.as_mut()
            && fb.in_tree
        {
            // SAFETY: `fb.sc` is live; detaching fallback slot when returning to direct overlays.
            unsafe { detach_slot_in_tx(tx, fb.sc.as_ptr()) };
            fb.in_tree = false;
            fb.current_cb = None;
            fb.current_lease = None;
            fb.last_geometry = None;
            return self
                .fallback_release_slot
                .take()
                .map(|slot| (fb.sc.as_ptr() as usize, slot));
        }
        None
    }

    pub(super) fn detach_all_controls(&mut self, root: NonNull<ASurfaceControl>) {
        let tx = SurfaceTransaction::new();
        let mut replaced_by_sc = HashMap::new();
        let mut fallback_release = None;
        let mut controls_to_release = Vec::with_capacity(self.buffer_slots.len() + 2);
        for mut slot in self.buffer_slots.drain(..) {
            if let Some(ref tx) = tx {
                // SAFETY: `slot.sc` is owned by `SurfaceControlPresenter` and live.
                unsafe { detach_slot_in_tx(tx, slot.sc.as_ptr()) };
            }
            if let Some(pin) = slot.current_lease.take() {
                replaced_by_sc.insert(slot.sc.as_ptr() as usize, pin);
            }
            controls_to_release.push(SendSurfaceControl(slot.sc));
        }
        if let Some(fb) = self.fallback_slot.take() {
            if let Some(ref tx) = tx {
                // SAFETY: `fb.sc` is owned by `SurfaceControlPresenter` and live.
                unsafe { detach_slot_in_tx(tx, fb.sc.as_ptr()) };
            }
            fallback_release = self
                .fallback_release_slot
                .take()
                .map(|release_slot| (fb.sc.as_ptr() as usize, release_slot));
            controls_to_release.push(SendSurfaceControl(fb.sc));
        }
        controls_to_release.push(SendSurfaceControl(root));
        if let Some(tx) = tx {
            // SAFETY: `root` is owned by `SurfaceControlPresenter` and live; detached atomically
            // before releasing external leases and controls in `OnComplete`.
            unsafe {
                ASurfaceTransaction_reparent(tx.as_ptr(), root.as_ptr(), std::ptr::null_mut());
            }
            apply_detach_transaction(tx, replaced_by_sc, fallback_release, controls_to_release);
        } else {
            drop(replaced_by_sc);
            drop(fallback_release);
            for sc in controls_to_release {
                // SAFETY: Transaction creation failed; release owned `ASurfaceControl` directly.
                unsafe { ASurfaceControl_release(sc.0.as_ptr()) };
            }
        }
    }
}
