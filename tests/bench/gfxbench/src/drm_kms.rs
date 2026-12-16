//! Direct Linux DRM/KMS ioctl wrapper over bindgen-generated `<drm/drm_mode.h>` bindings.

#![cfg(target_os = "linux")]

use std::mem::size_of;
use std::time::{Duration, Instant};

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    reason = "bindgen-generated Linux DRM/KMS UAPI bindings"
)]
pub mod sys {
    include!(concat!(env!("OUT_DIR"), "/drm_sys.rs"));
}

#[allow(
    dead_code,
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    unsafe_op_in_unsafe_fn,
    clippy::all,
    reason = "bindgen-generated GBM dynamic library bindings"
)]
pub mod gbm {
    include!(concat!(env!("OUT_DIR"), "/gbm_sys.rs"));
}

pub fn load_gbm() -> Result<gbm::GbmLib, String> {
    let mut last_err = String::new();
    for name in ["libgbm.so.1", "libasl-gbm.so", "libgbm.so"] {
        // SAFETY: loads the guest GBM library by standard SONAME via bindgen/libloading.
        match unsafe { gbm::GbmLib::new(name) } {
            Ok(lib) => return Ok(lib),
            Err(err) => last_err = err.to_string(),
        }
    }
    Err(format!("failed to load libgbm: {last_err}"))
}

pub struct KmsDisplay {
    pub fd: i32,
    pub crtc_id: u32,
    pub connector_id: u32,
    pub mode: sys::drm_mode_modeinfo,
}

fn ioctl_retry<T>(fd: i32, req: libc::c_ulong, arg: &mut T) -> Result<(), String> {
    loop {
        // SAFETY: `fd` is an open `/dev/dri/card0` descriptor and `arg` matches bindgen Linux UAPI.
        let rc = unsafe { libc::ioctl(fd, req as _, arg as *mut T) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        let code = err.raw_os_error().unwrap_or(0);
        if code != libc::EINTR && code != libc::EAGAIN {
            return Err(format!("drm ioctl 0x{req:x} failed: {err}"));
        }
    }
}

impl KmsDisplay {
    pub fn open_card0() -> Result<Self, String> {
        let path = std::ffi::CString::new("/dev/dri/card0").map_err(|e| e.to_string())?;
        // SAFETY: `path` is NUL-terminated.
        let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if fd < 0 {
            return Err(format!(
                "open /dev/dri/card0 failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut res = sys::drm_mode_card_res::default();
        if let Err(e) = ioctl_retry(fd, sys::GFXBENCH_DRM_IOCTL_MODE_GETRESOURCES, &mut res) {
            // SAFETY: closes owned fd on failure.
            unsafe { libc::close(fd) };
            return Err(e);
        }
        let mut crtcs = vec![0u32; res.count_crtcs as usize];
        let mut conns = vec![0u32; res.count_connectors as usize];
        let mut fbs = vec![0u32; res.count_fbs as usize];
        let mut encs = vec![0u32; res.count_encoders as usize];
        res.crtc_id_ptr = crtcs.as_mut_ptr() as u64;
        res.connector_id_ptr = conns.as_mut_ptr() as u64;
        res.fb_id_ptr = fbs.as_mut_ptr() as u64;
        res.encoder_id_ptr = encs.as_mut_ptr() as u64;
        if let Err(e) = ioctl_retry(fd, sys::GFXBENCH_DRM_IOCTL_MODE_GETRESOURCES, &mut res) {
            // SAFETY: closes owned fd on failure.
            unsafe { libc::close(fd) };
            return Err(e);
        }
        let crtc_id = *crtcs
            .first()
            .ok_or_else(|| "no DRM CRTC available".to_string())?;
        let connector_id = *conns
            .first()
            .ok_or_else(|| "no DRM connector available".to_string())?;

        let mut conn = sys::drm_mode_get_connector {
            connector_id,
            ..Default::default()
        };
        if let Err(e) = ioctl_retry(fd, sys::GFXBENCH_DRM_IOCTL_MODE_GETCONNECTOR, &mut conn) {
            // SAFETY: closes owned fd on failure.
            unsafe { libc::close(fd) };
            return Err(e);
        }
        let mut modes = vec![sys::drm_mode_modeinfo::default(); conn.count_modes.max(1) as usize];
        let mut prop_ids = vec![0u32; conn.count_props.max(1) as usize];
        let mut prop_vals = vec![0u64; conn.count_props.max(1) as usize];
        let mut conn_encs = vec![0u32; conn.count_encoders.max(1) as usize];
        conn.modes_ptr = modes.as_mut_ptr() as u64;
        conn.props_ptr = prop_ids.as_mut_ptr() as u64;
        conn.prop_values_ptr = prop_vals.as_mut_ptr() as u64;
        conn.encoders_ptr = conn_encs.as_mut_ptr() as u64;
        if let Err(e) = ioctl_retry(fd, sys::GFXBENCH_DRM_IOCTL_MODE_GETCONNECTOR, &mut conn) {
            // SAFETY: closes owned fd on failure.
            unsafe { libc::close(fd) };
            return Err(e);
        }
        if conn.count_modes == 0 || modes[0].hdisplay == 0 || modes[0].vdisplay == 0 {
            // SAFETY: closes owned fd on failure.
            unsafe { libc::close(fd) };
            return Err("DRM connector reported zero valid modes".to_string());
        }
        Ok(Self {
            fd,
            crtc_id,
            connector_id,
            mode: modes[0],
        })
    }

    pub fn add_fb2(
        &self,
        width: u32,
        height: u32,
        fourcc: u32,
        bo_handle: u32,
        pitch: u32,
    ) -> Result<u32, String> {
        let mut cmd = sys::drm_mode_fb_cmd2 {
            width,
            height,
            pixel_format: fourcc,
            handles: [bo_handle, 0, 0, 0],
            pitches: [pitch, 0, 0, 0],
            ..Default::default()
        };
        ioctl_retry(self.fd, sys::GFXBENCH_DRM_IOCTL_MODE_ADDFB2, &mut cmd)?;
        Ok(cmd.fb_id)
    }

    pub fn rm_fb(&self, mut fb_id: u32) {
        let _ = ioctl_retry(self.fd, sys::GFXBENCH_DRM_IOCTL_MODE_RMFB, &mut fb_id);
    }

    pub fn set_crtc(&self, fb_id: u32) -> Result<(), String> {
        let mut conn_id = self.connector_id;
        let mut crtc = sys::drm_mode_crtc {
            set_connectors_ptr: (&raw mut conn_id) as u64,
            count_connectors: 1,
            crtc_id: self.crtc_id,
            fb_id,
            mode_valid: 1,
            mode: self.mode,
            ..Default::default()
        };
        ioctl_retry(self.fd, sys::GFXBENCH_DRM_IOCTL_MODE_SETCRTC, &mut crtc)
    }

    pub fn page_flip_and_wait(&self, fb_id: u32, seq: u64, timeout_ms: i32) -> Result<(), String> {
        let mut flip = sys::drm_mode_crtc_page_flip {
            crtc_id: self.crtc_id,
            fb_id,
            flags: sys::DRM_MODE_PAGE_FLIP_EVENT,
            reserved: 0,
            user_data: seq,
        };
        ioctl_retry(self.fd, sys::GFXBENCH_DRM_IOCTL_MODE_PAGE_FLIP, &mut flip)?;
        self.wait_flip_event(seq, timeout_ms)
    }

    fn wait_flip_event(&self, expected_seq: u64, timeout_ms: i32) -> Result<(), String> {
        let deadline =
            Instant::now() + Duration::from_millis(u64::try_from(timeout_ms.max(1)).unwrap_or(1));
        let mut buf = [0u8; 512];
        loop {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .as_millis();
            if remaining == 0 {
                return Err(format!(
                    "timed out waiting for DRM flip event {expected_seq}"
                ));
            }
            let mut pfd = libc::pollfd {
                fd: self.fd,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` points to one valid `pollfd`.
            let prc = unsafe {
                libc::poll(
                    &raw mut pfd,
                    1,
                    i32::try_from(remaining).unwrap_or(i32::MAX),
                )
            };
            if prc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(format!("poll /dev/dri/card0 failed: {err}"));
            }
            if prc == 0 {
                return Err(format!(
                    "timed out waiting for DRM flip event {expected_seq}"
                ));
            }
            // SAFETY: `buf` is valid writable memory of length `buf.len()`.
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                return Err(format!("read /dev/dri/card0 event failed: {err}"));
            }
            let mut offset = 0usize;
            let total = usize::try_from(n).unwrap_or(0);
            while offset + size_of::<sys::drm_event_vblank>() <= total {
                let mut ev = sys::drm_event_vblank::default();
                // SAFETY: bounds verified above; unaligned copy into POD struct.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        buf.as_ptr().add(offset),
                        (&raw mut ev).cast::<u8>(),
                        size_of::<sys::drm_event_vblank>(),
                    );
                }
                if ev.base.length == 0 {
                    break;
                }
                if ev.base.type_ == sys::DRM_EVENT_FLIP_COMPLETE && ev.user_data == expected_seq {
                    return Ok(());
                }
                offset += ev.base.length as usize;
            }
        }
    }
}

impl Drop for KmsDisplay {
    fn drop(&mut self) {
        if self.fd >= 0 {
            // SAFETY: `self.fd` is exclusively owned by `KmsDisplay`.
            unsafe { libc::close(self.fd) };
        }
    }
}
