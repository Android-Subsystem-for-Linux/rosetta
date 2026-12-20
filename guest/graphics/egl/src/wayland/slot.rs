//! Wayland swapchain `Slot` allocation, destruction, and syncobj/wl_buffer release polling.

use super::{Display, Result, listeners::BUFFER_LISTENER};
use crate::{
    native::Buffer,
    syncobj::{SlotSync, SurfaceSync, timeline_wait},
    wayland_client::WlArgument,
};
use asl_drm_uapi::{DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR};
use std::{
    ffi::c_void,
    os::fd::{AsRawFd, BorrowedFd},
    ptr,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

// Lazy upper bound on Wayland EGL swapchain buffers: Tier 1 ASurfaceControl @ 120 Hz can pin
// 1 displayed + up to 2 submitted transactions in SurfaceFlinger + 1 latest pending commit +
// 1 current draw buffer, needing a 6th slot to keep immediate/mailbox unthrottled without
// stalling on ASurfaceTransaction_OnComplete. Low-rate and Tier 2 clients stop at 2-4 slots.
const MAX_SWAPCHAIN_SLOTS: usize = 6;

pub(crate) struct Slot {
    pub buffer: Buffer,
    pub size: (u16, u16),
    pub last_submitted: Option<u64>,
    pub(super) wl_buffer: *mut c_void,
    pub(super) busy: Arc<AtomicBool>,
    pub(super) sync: Option<SlotSync>,
}

impl Display {
    pub fn slot(&self, buffer: Buffer, size: (u16, u16)) -> Result<Slot> {
        let stride = u32::from(size.0) * 4;
        let busy = Arc::new(AtomicBool::new(false));
        let sync = self
            .surface_sync
            .as_ref()
            .map(SurfaceSync::create_slot)
            .transpose()?;

        let mut create_params_args = [WlArgument { o: ptr::null_mut() }];
        // SAFETY: zwp_linux_dmabuf_v1::create_params is opcode 1 ("n").
        let params = unsafe {
            (self.client.proxy_marshal_array_constructor_versioned)(
                self.dmabuf,
                1,
                create_params_args.as_mut_ptr(),
                &*self.client.params_interface,
                self.dmabuf_version,
            )
        };
        if params.is_null() {
            if let (Some(ss), Some(s)) = (self.surface_sync.as_ref(), sync.as_ref()) {
                ss.destroy_slot(s);
            }
            return Err("zwp_linux_dmabuf_v1::create_params failed".into());
        }

        let modifier = if buffer.is_linear() {
            DRM_FORMAT_MOD_LINEAR
        } else {
            DRM_FORMAT_MOD_INVALID
        };
        let mut add_args = [
            WlArgument {
                h: buffer.dmabuf_fd().as_raw_fd(),
            },
            WlArgument { u: 0 }, // plane_idx
            WlArgument { u: 0 }, // offset
            WlArgument { u: stride },
            WlArgument {
                u: (modifier >> 32) as u32,
            },
            WlArgument { u: modifier as u32 },
        ];
        let mut immed_args = [
            WlArgument { o: ptr::null_mut() },
            WlArgument {
                i: i32::from(size.0),
            },
            WlArgument {
                i: i32::from(size.1),
            },
            WlArgument {
                u: buffer.drm_format(),
            },
            WlArgument { u: 0 }, // flags
        ];
        // SAFETY: zwp_linux_buffer_params_v1::add (opcode 1, "huuuuu") dups the FD before returning;
        // create_immed (opcode 3, "2niiuu") creates wl_buffer immediately; destroy (opcode 0) frees params.
        let wl_buffer = unsafe {
            (self.client.proxy_marshal_array)(params, 1, add_args.as_mut_ptr());
            let wl_buffer = (self.client.proxy_marshal_array_constructor_versioned)(
                params,
                3,
                immed_args.as_mut_ptr(),
                self.client.wl_buffer_interface,
                1,
            );
            (self.client.proxy_marshal_array)(params, 0, ptr::null_mut());
            (self.client.proxy_destroy)(params);
            wl_buffer
        };
        if wl_buffer.is_null() {
            if let (Some(ss), Some(s)) = (self.surface_sync.as_ref(), sync.as_ref()) {
                ss.destroy_slot(s);
            }
            return Err("zwp_linux_buffer_params_v1::create_immed failed".into());
        }
        // SAFETY: wl_buffer inherits our private queue; busy stays pinned in Slot until destroy.
        unsafe {
            (self.client.proxy_add_listener)(
                wl_buffer,
                BUFFER_LISTENER.0.as_ptr(),
                Arc::as_ptr(&busy) as *mut c_void,
            );
        }
        Ok(Slot {
            buffer,
            size,
            last_submitted: None,
            wl_buffer,
            busy,
            sync,
        })
    }

    pub fn release(&self, slot: &Slot) {
        if let (Some(ss), Some(s)) = (self.surface_sync.as_ref(), slot.sync.as_ref()) {
            ss.destroy_slot(s);
        }
        // SAFETY: wl_buffer::destroy is opcode 0 on a live wl_buffer proxy.
        unsafe {
            (self.client.proxy_marshal_array)(slot.wl_buffer, 0, ptr::null_mut());
            (self.client.proxy_destroy)(slot.wl_buffer);
        }
    }

    pub fn available(&mut self, slots: &mut [Slot], current: usize) -> Result<usize> {
        self.dispatch_pending()?;
        if self.interval > 0 {
            while !self.frame_cb.load(Ordering::Acquire).is_null() {
                self.dispatch_blocking()?;
            }
        }
        if let Some(ss) = self.surface_sync.as_ref() {
            return Self::available_syncobj(ss.drm_fd(), slots, current);
        }
        loop {
            if let Some(i) = slots
                .iter()
                .enumerate()
                .position(|(i, s)| i != current && !s.busy.load(Ordering::Acquire))
            {
                return Ok(i);
            }
            if slots.len() < MAX_SWAPCHAIN_SLOTS {
                return Ok(slots.len());
            }
            self.dispatch_blocking()?;
        }
    }

    fn available_syncobj(
        drm_fd: BorrowedFd<'_>,
        slots: &mut [Slot],
        current: usize,
    ) -> Result<usize> {
        let mut wait_indices = [0usize; MAX_SWAPCHAIN_SLOTS];
        let mut wait_handles = [0u32; MAX_SWAPCHAIN_SLOTS];
        let mut wait_points = [0u64; MAX_SWAPCHAIN_SLOTS];
        let mut wait_len = 0usize;
        for (i, slot) in slots.iter_mut().enumerate() {
            if i == current {
                continue;
            }
            let Some(sync) = slot.sync.as_mut() else {
                if !slot.busy.load(Ordering::Acquire) {
                    return Ok(i);
                }
                continue;
            };
            if !sync.pending_release {
                return Ok(i);
            }
            if timeline_wait(drm_fd, &[sync.release_handle], &[sync.release_point], 0)?.is_some() {
                sync.pending_release = false;
                return Ok(i);
            }
            if wait_len < MAX_SWAPCHAIN_SLOTS {
                wait_indices[wait_len] = i;
                wait_handles[wait_len] = sync.release_handle;
                wait_points[wait_len] = sync.release_point;
                wait_len += 1;
            }
        }
        if slots.len() < MAX_SWAPCHAIN_SLOTS {
            return Ok(slots.len());
        }
        if wait_len == 0 {
            return Ok(0);
        }
        if let Some(first) = timeline_wait(
            drm_fd,
            &wait_handles[..wait_len],
            &wait_points[..wait_len],
            i64::MAX,
        )? {
            let idx = wait_indices[first];
            if let Some(sync) = slots[idx].sync.as_mut() {
                sync.pending_release = false;
            }
            return Ok(idx);
        }
        Ok(wait_indices[0])
    }
}
