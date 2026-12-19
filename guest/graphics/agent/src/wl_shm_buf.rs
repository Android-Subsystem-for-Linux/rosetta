//! Shared Wayland helpers: `memfd` backing buffers, zero-input transparent cursor-tracking
//! surfaces backed by a 1x1 ARGB8888 `wl_shm` buffer, and the prepare-poll-read-dispatch pump.

use std::ffi::CStr;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::{AsFd, BorrowedFd};

use anyhow::{Context, Result};
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_region, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Dispatch, EventQueue, QueueHandle};

/// Creates a `CLOEXEC` anonymous `memfd`, writes `bytes`, and rewinds to offset 0.
pub(crate) fn write_memfd(name: &CStr, bytes: &[u8]) -> Option<std::fs::File> {
    let fd = rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC).ok()?;
    let mut file = std::fs::File::from(fd);
    file.write_all(bytes).ok()?;
    file.seek(SeekFrom::Start(0)).ok()?;
    Some(file)
}

/// Allocates a 1x1 fully transparent ARGB8888 `wl_buffer` backed by a 4-byte `memfd`.
/// Destroys the temporary `wl_shm_pool` immediately; Wayland keeps the buffer valid until destroyed.
pub(crate) fn create_transparent_1x1_buffer<D>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<D>,
) -> Option<wl_buffer::WlBuffer>
where
    D: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    let file = write_memfd(c"asl-transparent-1x1", &[0u8; 4])?;
    let pool = shm.create_pool(file.as_fd(), 4, qh, ());
    let buffer = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, qh, ());
    pool.destroy();
    Some(buffer)
}

/// Assigns an empty `wl_region` as `surface`'s input region so pointer and touch events pass
/// straight through the transparent tracking surface to underlying windows.
pub(crate) fn set_empty_input_region<D>(
    compositor: &wl_compositor::WlCompositor,
    surface: &wl_surface::WlSurface,
    qh: &QueueHandle<D>,
) where
    D: Dispatch<wl_region::WlRegion, ()> + 'static,
{
    let region = compositor.create_region(qh, ());
    surface.set_input_region(Some(&region));
    region.destroy();
}

/// Drives one prepare-read / poll / read / dispatch iteration on a Wayland `EventQueue`.
pub(crate) fn pump_wayland_queue<D>(
    queue: &mut EventQueue<D>,
    state: &mut D,
    label: &str,
    poll_fn: impl FnOnce(BorrowedFd<'_>, &mut D) -> Result<bool>,
) -> Result<()> {
    if let Some(guard) = queue.prepare_read() {
        let wl_ready = poll_fn(guard.connection_fd(), state)?;
        if wl_ready {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(ref err)) if err.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(err) => {
                    return Err(err).with_context(|| format!("{label} wayland read failed"));
                }
            }
        } else {
            drop(guard);
        }
    }
    queue
        .dispatch_pending(state)
        .with_context(|| format!("{label} wayland dispatch failed"))?;
    Ok(())
}
