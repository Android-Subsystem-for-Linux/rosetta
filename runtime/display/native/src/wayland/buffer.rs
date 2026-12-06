//! SIGBUS-safe `wl_shm` pools, `zwp_linux_dmabuf_v1` v4 (with `GpuRegistry` lookup and
//! `ColorBuffer` refcounting), and `wp_single_pixel_buffer_manager_v1`.

use std::collections::HashMap;
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;

use rustix::io::pread;
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    backend::ClientId,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_shm::{self, Format as WlShmFormat, WlShm},
        wl_shm_pool::{self, WlShmPool},
    },
};

use crate::pixel::{PixelRect, wl_shm_format_to_drm};

use super::state::CompositorState;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PoolId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BufferId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DmabufParamsId(pub u64);

/// Read-only `MAP_SHARED` mapping created ONLY for `F_SEAL_SHRINK`-sealed `wl_shm` pools.
struct ShmMapping {
    ptr: *mut libc::c_void,
    len: usize,
}

// SAFETY: Mapping is read-only and owned exclusively on the single `calloop` Wayland thread.
unsafe impl Send for ShmMapping {}

impl ShmMapping {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn map_read_only(fd: &OwnedFd, len: usize) -> Option<Self> {
        if len == 0 {
            return None;
        }
        // SAFETY: Mapping `len` bytes read-only from an owned fd verified with `F_SEAL_SHRINK`
        // and `st_size >= len` so reading cannot raise `SIGBUS`.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            None
        } else {
            Some(Self { ptr, len })
        }
    }

    fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.ptr` is a live read-only mapping of `self.len` bytes until `Drop`.
        unsafe { std::slice::from_raw_parts(self.ptr.cast::<u8>(), self.len) }
    }
}

impl Drop for ShmMapping {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came from a successful `libc::mmap` call.
        unsafe {
            libc::munmap(self.ptr, self.len);
        }
    }
}

pub struct ShmPoolData {
    fd: OwnedFd,
    pub size: usize,
    mapping: Option<ShmMapping>,
}

impl ShmPoolData {
    fn new(fd: OwnedFd, size: usize) -> Self {
        let mapping = try_sealed_mmap(&fd, size);
        Self { fd, size, mapping }
    }

    fn resize(&mut self, new_size: usize) {
        self.size = new_size;
        self.mapping = try_sealed_mmap(&self.fd, new_size);
    }

    /// Reads the byte rows covering `rect` at `offset` with `stride` without risking `SIGBUS`.
    /// Returns `(slice_starting_at_rect_y_row0, local_rect_y_zero)` by referencing either the
    /// sealed mmap directly (zero copy) or `scratch` filled via `pread` for unsealed fds.
    pub fn read_rect_rows<'a>(
        &'a self,
        offset: usize,
        stride: usize,
        rect: PixelRect,
        scratch: &'a mut Vec<u8>,
    ) -> Result<(&'a [u8], PixelRect), &'static str> {
        let first_row_off = rect
            .y
            .checked_mul(stride)
            .and_then(|v| offset.checked_add(v))
            .ok_or("shm offset overflow")?;
        let span_bytes = rect.height.checked_mul(stride).ok_or("shm span overflow")?;
        let end_off = first_row_off
            .checked_add(span_bytes)
            .ok_or("shm end overflow")?;
        if end_off > self.size {
            return Err("shm read exceeds pool size");
        }

        let local_rect = PixelRect {
            x: rect.x,
            y: 0,
            width: rect.width,
            height: rect.height,
        };

        if let Some(map) = &self.mapping {
            let bytes = map.as_slice();
            if end_off <= bytes.len() {
                return Ok((&bytes[first_row_off..end_off], local_rect));
            }
        }

        scratch.resize(span_bytes, 0);
        let mut filled = 0usize;
        while filled < span_bytes {
            let n = pread(
                &self.fd,
                &mut scratch[filled..],
                (first_row_off + filled) as u64,
            )
            .map_err(|_| "shm pread failed")?;
            if n == 0 {
                return Err("shm fd truncated below declared pool size");
            }
            filled += n;
        }
        Ok((scratch.as_slice(), local_rect))
    }
}

#[derive(Clone, Debug)]
pub enum BufferKind {
    Shm {
        pool_id: PoolId,
        offset: usize,
        width: i32,
        height: i32,
        stride: usize,
        drm_fourcc: u32,
    },
    Dmabuf {
        cb_handle: u32,
        width: i32,
        height: i32,
        drm_fourcc: u32,
        y_invert: bool,
    },
    SinglePixel {
        r: u8,
        g: u8,
        b: u8,
        a: u8,
    },
}

pub struct BufferData {
    pub resource: WlBuffer,
    pub kind: BufferKind,
}

#[derive(Default)]
pub struct DmabufPlane {
    pub fd: Option<OwnedFd>,
    pub offset: u32,
    pub stride: u32,
    pub modifier: u64,
}

#[derive(Default)]
pub struct DmabufParamsData {
    pub plane0: Option<DmabufPlane>,
    pub extra_planes: bool,
    pub used: bool,
}

#[derive(Default)]
pub struct BufferStore {
    pub pools: HashMap<PoolId, ShmPoolData>,
    pub buffers: HashMap<BufferId, BufferData>,
    pub dmabuf_params: HashMap<DmabufParamsId, DmabufParamsData>,
    pub read_scratch: Vec<u8>,
    pub pack_scratch: Vec<u8>,
}

impl BufferStore {
    pub fn has_buffer_referencing_cb(&self, cb_handle: u32) -> bool {
        self.buffers.values().any(|b| {
            matches!(
                b.kind,
                BufferKind::Dmabuf {
                    cb_handle: h,
                    ..
                } if h == cb_handle
            )
        })
    }
}

pub fn buffer_id(resource: &WlBuffer) -> Option<BufferId> {
    resource.data::<BufferId>().copied()
}

/// Creates a read-only sealed memfd (Linux/Android) or unlinked temp file (macOS host tests)
/// initialized with `data`, suitable for Wayland `keymap` and `dmabuf_feedback.format_table`.
pub fn create_sealed_memfd(name: &str, data: &[u8]) -> Result<OwnedFd, String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, memfd_create};
        let fd = memfd_create(name, MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)
            .map_err(|e| format!("memfd_create({name}): {e}"))?;
        write_all_fd(&fd, data)?;
        // Prefer F_SEAL_FUTURE_WRITE (Linux 5.1+) over F_SEAL_WRITE so read-only MAP_SHARED
        // mappings also succeed on this O_RDWR memfd; fall back to size seals on Linux < 5.1.
        let size_seals = SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL;
        if fcntl_add_seals(&fd, size_seals | SealFlags::FUTURE_WRITE).is_err() {
            let _ = fcntl_add_seals(&fd, size_seals);
        }
        Ok(fd)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rosetta-{name}-{}-{id}.tmp", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("create temp memfd {name}: {e}"))?;
        let _ = std::fs::remove_file(&path);
        let fd: OwnedFd = file.into();
        write_all_fd(&fd, data)?;
        Ok(fd)
    }
}

fn write_all_fd(fd: &OwnedFd, mut data: &[u8]) -> Result<(), String> {
    let mut off = 0u64;
    while !data.is_empty() {
        let n = rustix::io::pwrite(fd, data, off).map_err(|e| format!("pwrite memfd: {e}"))?;
        if n == 0 {
            return Err("pwrite memfd returned 0".into());
        }
        data = &data[n..];
        off += n as u64;
    }
    Ok(())
}

fn try_sealed_mmap(fd: &OwnedFd, size: usize) -> Option<ShmMapping> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{SealFlags, fcntl_get_seals, fstat};
        let seals = fcntl_get_seals(fd).ok()?;
        if !seals.contains(SealFlags::SHRINK) {
            return None;
        }
        let st = fstat(fd).ok()?;
        if st.st_size < 0 || (st.st_size as usize) < size {
            return None;
        }
        ShmMapping::map_read_only(fd, size)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = (fd, size);
        None
    }
}

// ---------------------------------------------------------------------------
// wl_shm / wl_shm_pool / wl_buffer
// ---------------------------------------------------------------------------

impl GlobalDispatch<WlShm, ()> for CompositorState {
    fn bind(
        _state: &mut Self,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlShm>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let shm = data_init.init(resource, ());
        shm.format(WlShmFormat::Argb8888);
        shm.format(WlShmFormat::Xrgb8888);
        shm.format(WlShmFormat::Abgr8888);
        shm.format(WlShmFormat::Xbgr8888);
    }
}

impl Dispatch<WlShm, ()> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WlShm,
        request: wl_shm::Request,
        _data: &(),
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            if size <= 0 {
                resource.post_error(wl_shm::Error::InvalidStride, "pool size must be positive");
                data_init.init(id, PoolId(0));
                return;
            }
            let pid = PoolId(state.alloc_id());
            data_init.init(id, pid);
            state
                .buffers
                .pools
                .insert(pid, ShmPoolData::new(fd, size as usize));
        }
    }
}

impl Dispatch<WlShmPool, PoolId> for CompositorState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &WlShmPool,
        request: wl_shm_pool::Request,
        pool_id: &PoolId,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let raw_fmt: u32 = format.into();
                let Some(drm_fourcc) = wl_shm_format_to_drm(raw_fmt) else {
                    resource.post_error(
                        wl_shm::Error::InvalidFormat,
                        format!("unsupported wl_shm format 0x{raw_fmt:08x}"),
                    );
                    data_init.init(id, BufferId(0));
                    return;
                };
                if width <= 0 || height <= 0 || offset < 0 || stride < width.saturating_mul(4) {
                    resource.post_error(
                        wl_shm::Error::InvalidStride,
                        format!("invalid shm buffer geometry {width}x{height} stride={stride} off={offset}"),
                    );
                    data_init.init(id, BufferId(0));
                    return;
                }
                let needed = (offset as usize)
                    .checked_add((stride as usize).saturating_mul(height as usize));
                let pool_size = state
                    .buffers
                    .pools
                    .get(pool_id)
                    .map(|p| p.size)
                    .unwrap_or(0);
                if needed.is_none_or(|end| end > pool_size) {
                    resource.post_error(wl_shm::Error::InvalidFd, "shm buffer exceeds pool size");
                    data_init.init(id, BufferId(0));
                    return;
                }
                let bid = BufferId(state.alloc_id());
                let buf = data_init.init(id, bid);
                state.buffers.buffers.insert(
                    bid,
                    BufferData {
                        resource: buf,
                        kind: BufferKind::Shm {
                            pool_id: *pool_id,
                            offset: offset as usize,
                            width,
                            height,
                            stride: stride as usize,
                            drm_fourcc,
                        },
                    },
                );
            }
            wl_shm_pool::Request::Resize { size } => {
                let Some(pool) = state.buffers.pools.get_mut(pool_id) else {
                    return;
                };
                if size < 0 || (size as usize) < pool.size {
                    resource.post_error(
                        wl_shm::Error::InvalidFd,
                        format!("wl_shm_pool cannot shrink from {} to {size}", pool.size),
                    );
                    return;
                }
                pool.resize(size as usize);
            }
            wl_shm_pool::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &WlShmPool, pool_id: &PoolId) {
        state.buffers.pools.remove(pool_id);
    }
}

impl Dispatch<WlBuffer, BufferId> for CompositorState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &WlBuffer,
        _request: wl_buffer::Request,
        _data: &BufferId,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(state: &mut Self, _client: ClientId, _resource: &WlBuffer, bid: &BufferId) {
        if let Some(buf) = state.buffers.buffers.remove(bid)
            && let BufferKind::Dmabuf { cb_handle, .. } = buf.kind
        {
            state.defer_close_cb(cb_handle);
        }
    }
}
