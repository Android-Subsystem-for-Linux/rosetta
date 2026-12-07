//! SIGBUS-safe Android `wl_shm` implementation (deliberately NOT using Smithay's `ShmState`
//! whose process-global `SIGBUS` handler conflicts with Android ART `libsigchain`):
//! `F_SEAL_SHRINK`-verified zero-copy read-only `mmap` with safe `pread` fallback for unsealed
//! client pools, plus `create_sealed_memfd` for read-only protocol tables.

use std::os::fd::AsFd;
#[cfg(any(target_os = "linux", target_os = "android"))]
use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};

use smithay::wayland::{Dispatch2, GlobalDispatch2};
use wayland_server::{
    Client, DataInit, DisplayHandle, New, Resource,
    protocol::{
        wl_buffer::{self, WlBuffer},
        wl_shm::{self, Format as WlShmFormat, WlShm},
        wl_shm_pool::{self, WlShmPool},
    },
};

use crate::bridge::ShmSource;
use crate::pixel::{PixelRect, wl_shm_format_to_drm};

use super::state::CompositorState;

/// Read-only `MAP_SHARED` mapping created ONLY for `F_SEAL_SHRINK`-sealed `wl_shm` pools.
struct ShmMapping {
    ptr: *mut libc::c_void,
    len: usize,
}

// SAFETY: Mapping is read-only and backed by an owned fd verified with `F_SEAL_SHRINK`.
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

pub struct ShmPoolInner {
    fd: OwnedFd,
    size: usize,
    mapping: Option<ShmMapping>,
}

impl ShmPoolInner {
    fn new(fd: OwnedFd, size: usize) -> Self {
        let mapping = try_sealed_mmap(&fd, size);
        Self { fd, size, mapping }
    }

    fn resize(&mut self, new_size: usize) {
        self.size = new_size;
        self.mapping = try_sealed_mmap(&self.fd, new_size);
    }

    /// Validates `rect` at `offset` with `stride` against the declared pool size and returns
    /// either a zero-copy slice into the sealed mapping or the raw `BorrowedFd` for `pread`.
    pub fn as_shm_source(
        &self,
        offset: usize,
        stride: usize,
        rect: PixelRect,
    ) -> Result<ShmSource<'_>, &'static str> {
        let row_bytes = rect.width.checked_mul(4).ok_or("shm row overflow")?;
        let x_bytes = rect.x.checked_mul(4).ok_or("shm x overflow")?;
        if x_bytes
            .checked_add(row_bytes)
            .is_none_or(|end| end > stride)
        {
            return Err("shm sub-rect exceeds stride");
        }
        let end_off = rect
            .y
            .checked_add(rect.height)
            .and_then(|last_row| last_row.checked_mul(stride))
            .and_then(|span| offset.checked_add(span))
            .ok_or("shm end overflow")?;
        if end_off > self.size {
            return Err("shm read exceeds pool size");
        }
        if let Some(map) = &self.mapping {
            let bytes = map.as_slice();
            if end_off <= bytes.len() {
                return Ok(ShmSource::Slice {
                    data: &bytes[offset..end_off],
                    src_stride: stride,
                });
            }
        }
        Ok(ShmSource::Fd {
            fd: self.fd.as_fd(),
            base_offset: offset,
            src_stride: stride,
        })
    }
}

pub struct ShmGlobalData;

pub struct ShmPoolUserData(Arc<Mutex<Option<ShmPoolInner>>>);

pub struct ShmBufferData {
    pub pool: Option<Arc<Mutex<Option<ShmPoolInner>>>>,
    pub offset: usize,
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub drm_fourcc: u32,
}

impl ShmBufferData {
    fn invalid() -> Self {
        Self {
            pool: None,
            offset: 0,
            width: 0,
            height: 0,
            stride: 0,
            drm_fourcc: 0,
        }
    }
}

/// Creates a read-only sealed memfd (Linux/Android) or unlinked temp file (macOS host tests)
/// initialized with `data`, suitable for Wayland `dmabuf_feedback.format_table`.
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
// Dispatch2: wl_shm / wl_shm_pool / wl_buffer (ShmBufferData)
// ---------------------------------------------------------------------------

impl GlobalDispatch2<WlShm, CompositorState> for ShmGlobalData {
    fn bind(
        &self,
        _state: &mut CompositorState,
        _dh: &DisplayHandle,
        _client: &Client,
        resource: New<WlShm>,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        let shm = data_init.init(resource, ShmGlobalData);
        shm.format(WlShmFormat::Argb8888);
        shm.format(WlShmFormat::Xrgb8888);
        shm.format(WlShmFormat::Abgr8888);
        shm.format(WlShmFormat::Xbgr8888);
    }
}

impl Dispatch2<WlShm, CompositorState> for ShmGlobalData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        resource: &WlShm,
        request: wl_shm::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, size } = request {
            if size <= 0 {
                resource.post_error(wl_shm::Error::InvalidStride, "pool size must be positive");
                data_init.init(id, ShmPoolUserData(Arc::new(Mutex::new(None))));
                return;
            }
            data_init.init(
                id,
                ShmPoolUserData(Arc::new(Mutex::new(Some(ShmPoolInner::new(
                    fd,
                    size as usize,
                ))))),
            );
        }
    }
}

impl Dispatch2<WlShmPool, CompositorState> for ShmPoolUserData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        resource: &WlShmPool,
        request: wl_shm_pool::Request,
        _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, CompositorState>,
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
                    data_init.init(id, ShmBufferData::invalid());
                    return;
                };
                if width <= 0 || height <= 0 || offset < 0 || stride < width.saturating_mul(4) {
                    resource.post_error(
                        wl_shm::Error::InvalidStride,
                        format!(
                            "invalid shm buffer geometry {width}x{height} stride={stride} off={offset}"
                        ),
                    );
                    data_init.init(id, ShmBufferData::invalid());
                    return;
                }
                let needed = (offset as usize)
                    .checked_add((stride as usize).saturating_mul(height as usize));
                let pool_size = self.0.lock().unwrap().as_ref().map_or(0, |p| p.size);
                if needed.is_none_or(|end| end > pool_size) {
                    resource.post_error(wl_shm::Error::InvalidFd, "shm buffer exceeds pool size");
                    data_init.init(id, ShmBufferData::invalid());
                    return;
                }
                data_init.init(
                    id,
                    ShmBufferData {
                        pool: Some(Arc::clone(&self.0)),
                        offset: offset as usize,
                        width,
                        height,
                        stride: stride as usize,
                        drm_fourcc,
                    },
                );
            }
            wl_shm_pool::Request::Resize { size } => {
                let mut guard = self.0.lock().unwrap();
                let Some(pool) = guard.as_mut() else {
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
}

impl Dispatch2<WlBuffer, CompositorState> for ShmBufferData {
    fn request(
        &self,
        _state: &mut CompositorState,
        _client: &Client,
        _resource: &WlBuffer,
        _request: wl_buffer::Request,
        _dh: &DisplayHandle,
        _data_init: &mut DataInit<'_, CompositorState>,
    ) {
    }
}
