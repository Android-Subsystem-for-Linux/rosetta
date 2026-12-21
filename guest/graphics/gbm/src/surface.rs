//! Full `gbm_surface` ring-buffered presentation queue for `EGL_PLATFORM_GBM_KHR` clients
//! (headless compositors, KMS/GBM renderers, and EGL-on-GBM test harnesses).

use std::collections::VecDeque;
use std::ffi::{c_int, c_uint};
use std::ptr;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::{GBM_BO_USE_PROTECTED, bo, drm, gbm_bo, gbm_bo_destroy, gbm_bo_get_fd, gbm_device};

const SURFACE_RING_CAPACITY: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SlotState {
    Free,
    Back,
    QueuedFront,
    LockedFront,
}

struct SurfaceSlot {
    bo: *mut gbm_bo,
    state: SlotState,
}

// SAFETY: Surface slots are exclusively accessed while holding `gbm_surface::inner`'s mutex.
unsafe impl Send for SurfaceSlot {}

struct SurfaceInner {
    slots: Vec<SurfaceSlot>,
    front_queue: VecDeque<usize>,
}

pub struct gbm_surface {
    device: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
    linear: bool,
    inner: Mutex<SurfaceInner>,
}

// SAFETY: Access to mutable ring state is serialized by `inner`; `device` outlives the surface per GBM spec.
unsafe impl Send for gbm_surface {}
// SAFETY: Shared access is synchronized via `inner`.
unsafe impl Sync for gbm_surface {}

impl gbm_surface {
    fn lock_inner(&self) -> MutexGuard<'_, SurfaceInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn create_surface_inner(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
    modifiers: Option<&[u64]>,
) -> *mut gbm_surface {
    if gbm.is_null() || width == 0 || height == 0 || (flags & GBM_BO_USE_PROTECTED) != 0 {
        return ptr::null_mut();
    }
    let Some(fmt) = drm::format_info(format) else {
        return ptr::null_mut();
    };
    if let Some(mods) = modifiers
        && !mods.is_empty()
        && !mods.iter().copied().any(drm::modifier_supported)
    {
        return ptr::null_mut();
    }
    let linear = drm::select_linear_layout(flags, modifiers);
    Box::into_raw(Box::new(gbm_surface {
        device: gbm,
        width,
        height,
        format: fmt.fourcc,
        flags,
        linear,
        inner: Mutex::new(SurfaceInner {
            slots: Vec::with_capacity(SURFACE_RING_CAPACITY),
            front_queue: VecDeque::with_capacity(SURFACE_RING_CAPACITY),
        }),
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_create(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    flags: u32,
) -> *mut gbm_surface {
    create_surface_inner(gbm, width, height, format, flags, None)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_create_with_modifiers2(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    modifiers: *const u64,
    count: c_uint,
    flags: u32,
) -> *mut gbm_surface {
    if count > 0 && modifiers.is_null() {
        return ptr::null_mut();
    }
    let mods = if count > 0 {
        // SAFETY: caller provides `count` valid modifier entries.
        Some(unsafe { std::slice::from_raw_parts(modifiers, count as usize) })
    } else {
        None
    };
    create_surface_inner(gbm, width, height, format, flags, mods)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_create_with_modifiers(
    gbm: *mut gbm_device,
    width: u32,
    height: u32,
    format: u32,
    modifiers: *const u64,
    count: c_uint,
) -> *mut gbm_surface {
    // SAFETY: forwards to `gbm_surface_create_with_modifiers2` with default flags.
    unsafe { gbm_surface_create_with_modifiers2(gbm, width, height, format, modifiers, count, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_has_free_buffers(surface: *mut gbm_surface) -> c_int {
    if surface.is_null() {
        return 0;
    }
    // SAFETY: `surface` is a live `gbm_surface*`.
    let inner = unsafe { &*surface }.lock_inner();
    let has_free = inner.slots.len() < SURFACE_RING_CAPACITY
        || inner.slots.iter().any(|s| s.state == SlotState::Free);
    i32::from(has_free)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_needs_free_buffers(surface: *mut gbm_surface) -> c_int {
    if surface.is_null() {
        return 0;
    }
    // SAFETY: `surface` is a live `gbm_surface*`.
    i32::from(unsafe { gbm_surface_has_free_buffers(surface) } == 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_lock_front_buffer(surface: *mut gbm_surface) -> *mut gbm_bo {
    if surface.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `surface` is a live `gbm_surface*`.
    let mut inner = unsafe { &*surface }.lock_inner();
    let Some(idx) = inner.front_queue.pop_front() else {
        return ptr::null_mut();
    };
    if let Some(slot) = inner.slots.get_mut(idx) {
        slot.state = SlotState::LockedFront;
        slot.bo
    } else {
        ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_release_buffer(surface: *mut gbm_surface, bo: *mut gbm_bo) {
    if surface.is_null() || bo.is_null() {
        return;
    }
    // SAFETY: `surface` is a live `gbm_surface*`.
    let mut inner = unsafe { &*surface }.lock_inner();
    if let Some(slot) = inner.slots.iter_mut().find(|s| s.bo == bo)
        && slot.state == SlotState::LockedFront
    {
        slot.state = SlotState::Free;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn gbm_surface_destroy(surface: *mut gbm_surface) {
    if surface.is_null() {
        return;
    }
    // SAFETY: `surface` was allocated by `gbm_surface_create*`.
    let boxed = unsafe { Box::from_raw(surface) };
    let mut inner = boxed
        .inner
        .into_inner()
        .unwrap_or_else(PoisonError::into_inner);
    for slot in inner.slots.drain(..) {
        // SAFETY: each slot BO is exclusively owned by this `gbm_surface`.
        unsafe { gbm_bo_destroy(slot.bo) };
    }
}

// ---------------------------------------------------------------------------
// Internal bridge consumed by `libasl.graphics.egl.so` for `EGL_PLATFORM_GBM_KHR`
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asl_gbm_surface_get_info(
    surface: *mut gbm_surface,
    width: *mut u32,
    height: *mut u32,
    format: *mut u32,
    flags: *mut u32,
) -> c_int {
    if surface.is_null() {
        return -1;
    }
    // SAFETY: `surface` is non-null; optional outputs are checked before write.
    unsafe {
        let surf = &*surface;
        if !width.is_null() {
            *width = surf.width;
        }
        if !height.is_null() {
            *height = surf.height;
        }
        if !format.is_null() {
            *format = surf.format;
        }
        if !flags.is_null() {
            *flags = surf.flags;
        }
    }
    0
}

/// Acquires a back buffer slot for `libasl.graphics.egl.so`.
///
/// When `imported_mask` has bit `slot_idx` set, the caller already holds an imported PRIME handle
/// for that immutable slot BO, so `fd_out` is set to `-1` without calling `gbm_bo_get_fd`.
///
/// # Safety
/// `surface`, `slot_out`, and `fd_out` must be valid non-null pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn asl_gbm_surface_acquire_back(
    surface: *mut gbm_surface,
    imported_mask: u32,
    slot_out: *mut u32,
    fd_out: *mut c_int,
) -> c_int {
    if surface.is_null() || slot_out.is_null() || fd_out.is_null() {
        return -1;
    }
    // SAFETY: `surface` is a live `gbm_surface*`.
    let surf = unsafe { &*surface };
    let mut inner = surf.lock_inner();

    let (idx, from_front_queue) =
        if let Some(free_idx) = inner.slots.iter().position(|s| s.state == SlotState::Free) {
            (free_idx, false)
        } else if inner.slots.len() < SURFACE_RING_CAPACITY {
            // SAFETY: `surf.device` is live while `surf` is alive.
            let new_bo = unsafe {
                bo::create_bo_inner(
                    surf.device,
                    surf.width,
                    surf.height,
                    surf.format,
                    surf.flags,
                    surf.linear,
                )
            };
            if new_bo.is_null() {
                return -1;
            }
            let new_idx = inner.slots.len();
            inner.slots.push(SurfaceSlot {
                bo: new_bo,
                state: SlotState::Free,
            });
            (new_idx, false)
        } else if let Some(&queued_idx) = inner.front_queue.front() {
            // Overwrite oldest unconsumed front buffer so EGL swaps never deadlock when no
            // consumer locks intermediate frames.
            (queued_idx, true)
        } else {
            return -1;
        };

    let already_imported = idx < u32::BITS as usize && (imported_mask & (1u32 << idx)) != 0;
    let fd = if already_imported {
        -1
    } else {
        let bo_ptr = inner.slots[idx].bo;
        // SAFETY: exports a fresh caller-owned PRIME dma-buf FD for `libasl.graphics.egl.so`.
        let exported = unsafe { gbm_bo_get_fd(bo_ptr) };
        if exported < 0 {
            return -1;
        }
        exported
    };
    if from_front_queue {
        let _ = inner.front_queue.pop_front();
    }
    inner.slots[idx].state = SlotState::Back;
    // SAFETY: `slot_out` and `fd_out` were checked non-null above.
    unsafe {
        *slot_out = idx as u32;
        *fd_out = fd;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asl_gbm_surface_present_slot(
    surface: *mut gbm_surface,
    slot_idx: u32,
) -> c_int {
    if surface.is_null() {
        return -1;
    }
    // SAFETY: `surface` is a live `gbm_surface*`.
    let mut inner = unsafe { &*surface }.lock_inner();
    let idx = slot_idx as usize;
    let Some(slot) = inner.slots.get_mut(idx) else {
        return -1;
    };
    slot.state = SlotState::QueuedFront;
    inner.front_queue.retain(|&i| i != idx);
    inner.front_queue.push_back(idx);
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn asl_gbm_surface_cancel_slot(
    surface: *mut gbm_surface,
    slot_idx: u32,
) -> c_int {
    if surface.is_null() {
        return -1;
    }
    // SAFETY: `surface` is a live `gbm_surface*`.
    let mut inner = unsafe { &*surface }.lock_inner();
    let Some(slot) = inner.slots.get_mut(slot_idx as usize) else {
        return -1;
    };
    if slot.state == SlotState::Back {
        slot.state = SlotState::Free;
        0
    } else {
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_device() -> gbm_device {
        gbm_device { fd: -1 }
    }

    fn fake_bo(dev: *mut gbm_device, handle: u32) -> *mut gbm_bo {
        Box::into_raw(Box::new(gbm_bo {
            device: dev,
            fd: -1,
            bo_handle: handle,
            width: 640,
            height: 480,
            stride: 640 * 4,
            size: 640 * 480 * 4,
            format: drm::DRM_FORMAT_ARGB8888,
            modifier: drm::DRM_FORMAT_MOD_INVALID,
            planes: 1,
            strides: [640 * 4, 0, 0, 0],
            offsets: [0; 4],
            user_data: ptr::null_mut(),
            destroy_user_data: None,
        }))
    }

    #[test]
    fn surface_ring_lock_release_and_destroy_lifecycle() {
        let mut dev = fake_device();
        let surf = unsafe {
            gbm_surface_create(
                &mut dev,
                640,
                480,
                drm::DRM_FORMAT_ARGB8888,
                drm::GBM_BO_USE_LINEAR,
            )
        };
        assert!(!surf.is_null());
        assert_eq!(unsafe { gbm_surface_has_free_buffers(surf) }, 1);
        assert!(unsafe { gbm_surface_lock_front_buffer(surf) }.is_null());

        let (mut w, mut h, mut fmt, mut flags) = (0, 0, 0, 0);
        assert_eq!(
            unsafe { asl_gbm_surface_get_info(surf, &mut w, &mut h, &mut fmt, &mut flags) },
            0
        );
        assert_eq!(
            (w, h, fmt, flags),
            (640, 480, drm::DRM_FORMAT_ARGB8888, drm::GBM_BO_USE_LINEAR)
        );

        // Seed 2 slots directly on host (non-Linux test) and verify FIFO present/lock/release.
        {
            let s = unsafe { &*surf };
            let mut inner = s.inner.lock().unwrap();
            inner.slots.push(SurfaceSlot {
                bo: fake_bo(&mut dev, 1),
                state: SlotState::Back,
            });
            inner.slots.push(SurfaceSlot {
                bo: fake_bo(&mut dev, 2),
                state: SlotState::Back,
            });
        }
        assert_eq!(unsafe { asl_gbm_surface_present_slot(surf, 0) }, 0);
        assert_eq!(unsafe { asl_gbm_surface_present_slot(surf, 1) }, 0);

        let b0 = unsafe { gbm_surface_lock_front_buffer(surf) };
        let b1 = unsafe { gbm_surface_lock_front_buffer(surf) };
        assert!(!b0.is_null() && !b1.is_null() && b0 != b1);
        assert!(unsafe { gbm_surface_lock_front_buffer(surf) }.is_null());

        unsafe {
            gbm_surface_release_buffer(surf, b0);
            gbm_surface_release_buffer(surf, b1);
            gbm_surface_destroy(surf);
        }
    }

    #[test]
    fn failed_acquire_back_fd_preserves_front_queue_slot() {
        let mut dev = fake_device();
        let surf = unsafe {
            gbm_surface_create(
                &mut dev,
                640,
                480,
                drm::DRM_FORMAT_ARGB8888,
                drm::GBM_BO_USE_LINEAR,
            )
        };
        assert!(!surf.is_null());
        {
            let s = unsafe { &*surf };
            let mut inner = s.inner.lock().unwrap();
            for handle in 1..=(SURFACE_RING_CAPACITY as u32) {
                inner.slots.push(SurfaceSlot {
                    bo: fake_bo(&mut dev, handle),
                    state: SlotState::Back,
                });
            }
        }
        for slot in 0..(SURFACE_RING_CAPACITY as u32) {
            assert_eq!(unsafe { asl_gbm_surface_present_slot(surf, slot) }, 0);
        }
        let mut out_slot = u32::MAX;
        let mut out_fd = -99;
        // On non-Linux host (or failed PRIME export), `gbm_bo_get_fd` returns -1; the ring slot
        // must remain in `front_queue` rather than being lost permanently.
        assert_eq!(
            unsafe { asl_gbm_surface_acquire_back(surf, 0, &mut out_slot, &mut out_fd) },
            -1
        );
        for _ in 0..SURFACE_RING_CAPACITY {
            assert!(!unsafe { gbm_surface_lock_front_buffer(surf) }.is_null());
        }
        assert!(unsafe { gbm_surface_lock_front_buffer(surf) }.is_null());
        unsafe { gbm_surface_destroy(surf) };
    }

    #[test]
    fn acquire_back_skips_prime_export_for_already_imported_slots() {
        let mut dev = fake_device();
        let surf = unsafe {
            gbm_surface_create(
                &mut dev,
                640,
                480,
                drm::DRM_FORMAT_ARGB8888,
                drm::GBM_BO_USE_LINEAR,
            )
        };
        assert!(!surf.is_null());
        {
            let s = unsafe { &*surf };
            let mut inner = s.inner.lock().unwrap();
            inner.slots.push(SurfaceSlot {
                bo: fake_bo(&mut dev, 1),
                state: SlotState::Free,
            });
            inner.slots.push(SurfaceSlot {
                bo: fake_bo(&mut dev, 2),
                state: SlotState::Free,
            });
        }

        // Slot 0 marked imported -> acquires cleanly without invoking `gbm_bo_get_fd`.
        let (mut slot, mut fd) = (u32::MAX, 42);
        assert_eq!(
            unsafe { asl_gbm_surface_acquire_back(surf, 1 << 0, &mut slot, &mut fd) },
            0
        );
        assert_eq!((slot, fd), (0, -1));

        // Slot 1 not in `imported_mask` -> attempts `gbm_bo_get_fd`, which returns -1 on fake BO.
        assert_eq!(
            unsafe { asl_gbm_surface_acquire_back(surf, 1 << 0, &mut slot, &mut fd) },
            -1
        );

        // Once slot 1 is also in `imported_mask`, it acquires with `fd == -1`.
        assert_eq!(
            unsafe { asl_gbm_surface_acquire_back(surf, (1 << 0) | (1 << 1), &mut slot, &mut fd) },
            0
        );
        assert_eq!((slot, fd), (1, -1));
        unsafe { gbm_surface_destroy(surf) };
    }

    #[test]
    fn cancel_slot_releases_back_buffer_only() {
        let mut dev = fake_device();
        let surf = unsafe {
            gbm_surface_create(
                &mut dev,
                640,
                480,
                drm::DRM_FORMAT_ARGB8888,
                drm::GBM_BO_USE_LINEAR,
            )
        };
        assert!(!surf.is_null());
        {
            let s = unsafe { &*surf };
            let mut inner = s.inner.lock().unwrap();
            for handle in 1..=(SURFACE_RING_CAPACITY as u32) {
                inner.slots.push(SurfaceSlot {
                    bo: fake_bo(&mut dev, handle),
                    state: SlotState::Back,
                });
            }
        }
        assert_eq!(unsafe { gbm_surface_has_free_buffers(surf) }, 0);
        assert_eq!(unsafe { asl_gbm_surface_cancel_slot(surf, 0) }, 0);
        assert_eq!(unsafe { gbm_surface_has_free_buffers(surf) }, 1);
        // Cancelling an already-Free slot or QueuedFront slot must fail.
        assert_eq!(unsafe { asl_gbm_surface_cancel_slot(surf, 0) }, -1);
        assert_eq!(unsafe { asl_gbm_surface_present_slot(surf, 1) }, 0);
        assert_eq!(unsafe { asl_gbm_surface_cancel_slot(surf, 1) }, -1);
        unsafe { gbm_surface_destroy(surf) };
    }
}
