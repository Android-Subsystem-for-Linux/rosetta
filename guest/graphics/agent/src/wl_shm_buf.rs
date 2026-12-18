//! Shared Wayland helpers for zero-input transparent cursor-tracking surfaces backed by a single
//! 1x1 transparent ARGB8888 `wl_shm` buffer.

use std::io::{Seek, SeekFrom, Write};
use std::os::fd::AsFd;

use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_region, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Dispatch, QueueHandle};

/// Allocates a 1x1 fully transparent ARGB8888 `wl_buffer` backed by a 4-byte `memfd`.
/// Destroys the temporary `wl_shm_pool` immediately; Wayland keeps the buffer valid until destroyed.
pub(crate) fn create_transparent_1x1_buffer<D>(
    shm: &wl_shm::WlShm,
    qh: &QueueHandle<D>,
) -> Option<wl_buffer::WlBuffer>
where
    D: Dispatch<wl_shm_pool::WlShmPool, ()> + Dispatch<wl_buffer::WlBuffer, ()> + 'static,
{
    let fd =
        rustix::fs::memfd_create(c"asl-transparent-1x1", rustix::fs::MemfdFlags::CLOEXEC).ok()?;
    let mut file = std::fs::File::from(fd);
    if file.write_all(&[0u8; 4]).is_err() || file.seek(SeekFrom::Start(0)).is_err() {
        return None;
    }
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
