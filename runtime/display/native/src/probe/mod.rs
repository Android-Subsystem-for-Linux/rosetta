//! Hardware EGL/GLES capability probe run before initializing gfxstream.
//! Verifies that the device exposes hardware-accelerated OpenGL ES >= 3.2.

mod vulkan;

pub use vulkan::{NativeVulkanDriver, VulkanDeviceInfo, probe_hardware_vulkan};

use std::ffi::{CStr, c_uint};

use crate::bridge::GpuDeviceInfo;
use crate::pixel::{is_software_renderer, parse_gles_version};
use asl_ndk_compat::egl::{
    EGL_PBUFFER_BIT, EglPbufferContext, GL_RENDERER, GL_VENDOR, GL_VERSION, glGetString,
};

fn read_gl_string(name: c_uint) -> String {
    // SAFETY: Caller has a current EGL/GLES context on this thread.
    let ptr = unsafe { glGetString(name) };
    if ptr.is_null() {
        String::new()
    } else {
        // SAFETY: `glGetString` returns a static null-terminated UTF-8/ASCII string.
        unsafe { CStr::from_ptr(ptr.cast()) }
            .to_string_lossy()
            .into_owned()
    }
}

/// Probes Android's default EGL display for hardware OpenGL ES >= 3.2 support.
/// Intentionally keeps `EGL_DEFAULT_DISPLAY` initialized for gfxstream reuse in this process.
pub fn probe_hardware_gles32() -> Result<GpuDeviceInfo, String> {
    let _ctx = EglPbufferContext::new(EGL_PBUFFER_BIT)?;
    let info = GpuDeviceInfo {
        vendor: read_gl_string(GL_VENDOR),
        renderer: read_gl_string(GL_RENDERER),
        version: read_gl_string(GL_VERSION),
    };
    validate_gpu_info(info)
}

fn validate_gpu_info(info: GpuDeviceInfo) -> Result<GpuDeviceInfo, String> {
    if is_software_renderer(&info.renderer) {
        return Err(format!(
            "software GLES renderer is not supported for display acceleration: {} / {} ({})",
            info.vendor, info.renderer, info.version
        ));
    }
    let Some((major, minor)) = parse_gles_version(&info.version) else {
        return Err(format!(
            "unrecognized OpenGL ES version string '{}' on {} / {}",
            info.version, info.vendor, info.renderer
        ));
    };
    if (major, minor) < (3, 2) {
        return Err(format!(
            "display acceleration requires OpenGL ES >= 3.2, found {}.{} on {} / {}",
            major, minor, info.vendor, info.renderer
        ));
    }
    Ok(info)
}
