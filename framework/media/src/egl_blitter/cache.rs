//! LRU-bounded `EGLImageKHR` external-OES / FBO target caches and persistent CPU upload textures
//! for [`super::EglBlitter`].

use std::collections::HashMap;
use std::ffi::{c_int, c_uint};

use asl_ndk_compat::ahb::OwnedAhb;
use asl_ndk_compat::egl::{
    EglImageKhr, EglRecordableContext, GL_CLAMP_TO_EDGE, GL_COLOR_ATTACHMENT0, GL_FRAMEBUFFER,
    GL_FRAMEBUFFER_COMPLETE, GL_LINEAR, GL_R8, GL_RED, GL_RG, GL_RG8, GL_RGBA, GL_TEXTURE_2D,
    GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_TEXTURE_MIN_FILTER, GL_TEXTURE_WRAP_S,
    GL_TEXTURE_WRAP_T, GL_UNPACK_ALIGNMENT, GL_UNPACK_ROW_LENGTH, GL_UNSIGNED_BYTE,
    glBindFramebuffer, glBindTexture, glCheckFramebufferStatus, glDeleteFramebuffers,
    glDeleteTextures, glFramebufferTexture2D, glGenFramebuffers, glGenTextures, glPixelStorei,
    glTexImage2D, glTexParameteri, glTexSubImage2D,
};

use super::{CpuNv12Frame, CpuRgbaFrame};

const MAX_IMAGE_CACHE: usize = 64;

/// Stable cache key identifying an imported `AHardwareBuffer` (`(ahb_ptr, api31_id)`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AhbCacheKey {
    pub ahb_ptr: usize,
    pub id: Option<u64>,
}

impl AhbCacheKey {
    pub fn from_ahb(ahb: &OwnedAhb) -> Self {
        Self {
            ahb_ptr: ahb.as_ptr() as usize,
            id: ahb.id(),
        }
    }
}

struct CachedExternalImage {
    egl_image: EglImageKhr,
    gl_tex: c_uint,
    last_seq: u64,
    /// Retains a `+1` ref on API 29-30 (`AHardwareBuffer_getId` unavailable) so the cached
    /// `AHardwareBuffer*` address cannot be freed and reused by a different buffer (pointer ABA).
    _pinned_ahb: Option<OwnedAhb>,
}

struct CachedFboTarget {
    egl_image: EglImageKhr,
    gl_tex: c_uint,
    fbo: c_uint,
    last_seq: u64,
    _pinned_ahb: Option<OwnedAhb>,
}

#[derive(Default)]
pub(super) struct BlitterCache {
    ext: HashMap<AhbCacheKey, CachedExternalImage>,
    fbo: HashMap<AhbCacheKey, CachedFboTarget>,
    seq: u64,
    pub nv12_y_tex: c_uint,
    pub nv12_uv_tex: c_uint,
    nv12_size: (u32, u32),
    pub rgba_tex: c_uint,
    rgba_size: (u32, u32),
}

impl BlitterCache {
    pub(super) fn image_count(&self) -> usize {
        self.ext.len() + self.fbo.len()
    }

    pub(super) fn evict(&mut self, ctx: &EglRecordableContext, key: AhbCacheKey) {
        let ext = self.ext.remove(&key);
        let fbo = self.fbo.remove(&key);
        if ext.is_none() && fbo.is_none() {
            return;
        }
        let current = ctx.make_current_surfaceless().is_ok();
        if let Some(entry) = ext {
            destroy_ext_entry(ctx, &entry, current);
        }
        if let Some(entry) = fbo {
            destroy_fbo_entry(ctx, &entry, current);
        }
    }

    pub(super) fn clear(&mut self, ctx: &EglRecordableContext) {
        if self.ext.is_empty() && self.fbo.is_empty() {
            return;
        }
        let current = ctx.make_current_surfaceless().is_ok();
        let exts: Vec<CachedExternalImage> = self.ext.drain().map(|(_, v)| v).collect();
        let fbos: Vec<CachedFboTarget> = self.fbo.drain().map(|(_, v)| v).collect();
        for entry in exts {
            destroy_ext_entry(ctx, &entry, current);
        }
        for entry in fbos {
            destroy_fbo_entry(ctx, &entry, current);
        }
    }

    pub(super) fn destroy_cpu_textures(&mut self) {
        // SAFETY: Caller ensures EGL context is current before deleting persistent textures.
        unsafe {
            if self.nv12_y_tex != 0 {
                glDeleteTextures(1, &self.nv12_y_tex);
                self.nv12_y_tex = 0;
            }
            if self.nv12_uv_tex != 0 {
                glDeleteTextures(1, &self.nv12_uv_tex);
                self.nv12_uv_tex = 0;
            }
            if self.rgba_tex != 0 {
                glDeleteTextures(1, &self.rgba_tex);
                self.rgba_tex = 0;
            }
        }
        self.nv12_size = (0, 0);
        self.rgba_size = (0, 0);
    }

    pub(super) fn get_or_import_external(
        &mut self,
        ctx: &EglRecordableContext,
        ahb: &OwnedAhb,
    ) -> Result<c_uint, String> {
        let key = AhbCacheKey::from_ahb(ahb);
        let seq = self.next_seq();
        if let Some(entry) = self.ext.get_mut(&key) {
            entry.last_seq = seq;
            return Ok(entry.gl_tex);
        }
        if self.ext.len() >= MAX_IMAGE_CACHE
            && let Some(oldest) = self
                .ext
                .iter()
                .min_by_key(|(_, v)| v.last_seq)
                .map(|(&k, _)| k)
            && let Some(evicted) = self.ext.remove(&oldest)
        {
            destroy_ext_entry(ctx, &evicted, true);
        }

        let egl_image = ctx.create_image_from_ahb(ahb)?;
        let mut gl_tex: c_uint = 0;
        // SAFETY: Context is current; binding external AHB `EGLImageKHR` to `GL_TEXTURE_EXTERNAL_OES`.
        unsafe {
            glGenTextures(1, &mut gl_tex);
            if gl_tex == 0 {
                ctx.destroy_image(egl_image);
                return Err("glGenTextures(EXTERNAL_OES) returned 0".into());
            }
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, gl_tex);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (ctx.api().gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_EXTERNAL_OES, egl_image);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);
        }
        self.ext.insert(
            key,
            CachedExternalImage {
                egl_image,
                gl_tex,
                last_seq: seq,
                _pinned_ahb: key.id.is_none().then(|| ahb.clone()),
            },
        );
        Ok(gl_tex)
    }

    pub(super) fn get_or_create_fbo_target(
        &mut self,
        ctx: &EglRecordableContext,
        ahb: &OwnedAhb,
    ) -> Result<c_uint, String> {
        let key = AhbCacheKey::from_ahb(ahb);
        let seq = self.next_seq();
        if let Some(entry) = self.fbo.get_mut(&key) {
            entry.last_seq = seq;
            return Ok(entry.fbo);
        }
        if self.fbo.len() >= MAX_IMAGE_CACHE
            && let Some(oldest) = self
                .fbo
                .iter()
                .min_by_key(|(_, v)| v.last_seq)
                .map(|(&k, _)| k)
            && let Some(evicted) = self.fbo.remove(&oldest)
        {
            destroy_fbo_entry(ctx, &evicted, true);
        }

        let egl_image = ctx.create_image_from_ahb(ahb)?;
        let (gl_tex, fbo) = bind_ahb_image_to_fbo(ctx, egl_image)?;
        self.fbo.insert(
            key,
            CachedFboTarget {
                egl_image,
                gl_tex,
                fbo,
                last_seq: seq,
                _pinned_ahb: key.id.is_none().then(|| ahb.clone()),
            },
        );
        Ok(fbo)
    }

    pub(super) fn upload_nv12(&mut self, frame: &CpuNv12Frame<'_>) -> Result<(), String> {
        let realloc = self.nv12_y_tex == 0
            || self.nv12_uv_tex == 0
            || self.nv12_size != (frame.width, frame.height);
        if self.nv12_y_tex == 0 {
            self.nv12_y_tex = create_linear_2d_texture()?;
        }
        if self.nv12_uv_tex == 0 {
            self.nv12_uv_tex = create_linear_2d_texture()?;
        }
        let uv_w = frame.width.div_ceil(2) as c_int;
        let uv_h = frame.height.div_ceil(2) as c_int;
        // SAFETY: Context is current and caller validated slice bounds & strides.
        unsafe {
            glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
            upload_2d_plane(
                self.nv12_y_tex,
                realloc,
                GL_R8 as c_int,
                GL_RED,
                frame.width as c_int,
                frame.height as c_int,
                frame.stride_y as c_int,
                frame.y.as_ptr(),
            );
            // `GL_UNPACK_ROW_LENGTH` counts pixels; each `GL_RG` pixel is 2 bytes.
            upload_2d_plane(
                self.nv12_uv_tex,
                realloc,
                GL_RG8 as c_int,
                GL_RG,
                uv_w,
                uv_h,
                (frame.stride_uv / 2) as c_int,
                frame.uv.as_ptr(),
            );
            glPixelStorei(GL_UNPACK_ROW_LENGTH, 0);
            glBindTexture(GL_TEXTURE_2D, 0);
        }
        self.nv12_size = (frame.width, frame.height);
        Ok(())
    }

    pub(super) fn upload_rgba(&mut self, frame: &CpuRgbaFrame<'_>) -> Result<(), String> {
        let realloc = self.rgba_tex == 0 || self.rgba_size != (frame.width, frame.height);
        if self.rgba_tex == 0 {
            self.rgba_tex = create_linear_2d_texture()?;
        }
        // SAFETY: Context is current and caller validated slice bounds & stride.
        unsafe {
            glPixelStorei(GL_UNPACK_ALIGNMENT, 1);
            upload_2d_plane(
                self.rgba_tex,
                realloc,
                GL_RGBA as c_int,
                GL_RGBA,
                frame.width as c_int,
                frame.height as c_int,
                (frame.stride_bytes / 4) as c_int,
                frame.data.as_ptr(),
            );
            glPixelStorei(GL_UNPACK_ROW_LENGTH, 0);
            glBindTexture(GL_TEXTURE_2D, 0);
        }
        self.rgba_size = (frame.width, frame.height);
        Ok(())
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }
}

#[allow(clippy::too_many_arguments, reason = "direct glTex*Image2D wrapper")]
unsafe fn upload_2d_plane(
    tex: c_uint,
    realloc: bool,
    internal_fmt: c_int,
    fmt: c_uint,
    width: c_int,
    height: c_int,
    row_len_px: c_int,
    pixels: *const u8,
) {
    // SAFETY: Caller guarantees current context and valid readable pixel bounds.
    unsafe {
        glPixelStorei(GL_UNPACK_ROW_LENGTH, row_len_px);
        glBindTexture(GL_TEXTURE_2D, tex);
        if realloc {
            glTexImage2D(
                GL_TEXTURE_2D,
                0,
                internal_fmt,
                width,
                height,
                0,
                fmt,
                GL_UNSIGNED_BYTE,
                pixels.cast(),
            );
        } else {
            glTexSubImage2D(
                GL_TEXTURE_2D,
                0,
                0,
                0,
                width,
                height,
                fmt,
                GL_UNSIGNED_BYTE,
                pixels.cast(),
            );
        }
    }
}

fn bind_ahb_image_to_fbo(
    ctx: &EglRecordableContext,
    egl_image: EglImageKhr,
) -> Result<(c_uint, c_uint), String> {
    let mut gl_tex: c_uint = 0;
    let mut fbo: c_uint = 0;
    // SAFETY: Context is current; attaching `egl_image` to `GL_TEXTURE_2D` + FBO.
    unsafe {
        glGenTextures(1, &mut gl_tex);
        if gl_tex == 0 {
            ctx.destroy_image(egl_image);
            return Err("glGenTextures(FBO target) returned 0".into());
        }
        glBindTexture(GL_TEXTURE_2D, gl_tex);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        (ctx.api().gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_2D, egl_image);

        glGenFramebuffers(1, &mut fbo);
        if fbo == 0 {
            glBindTexture(GL_TEXTURE_2D, 0);
            glDeleteTextures(1, &gl_tex);
            ctx.destroy_image(egl_image);
            return Err("glGenFramebuffers(FBO target) returned 0".into());
        }
        glBindFramebuffer(GL_FRAMEBUFFER, fbo);
        glFramebufferTexture2D(
            GL_FRAMEBUFFER,
            GL_COLOR_ATTACHMENT0,
            GL_TEXTURE_2D,
            gl_tex,
            0,
        );
        let status = glCheckFramebufferStatus(GL_FRAMEBUFFER);
        glBindFramebuffer(GL_FRAMEBUFFER, 0);
        glBindTexture(GL_TEXTURE_2D, 0);
        if status != GL_FRAMEBUFFER_COMPLETE {
            glDeleteFramebuffers(1, &fbo);
            glDeleteTextures(1, &gl_tex);
            ctx.destroy_image(egl_image);
            return Err(format!("AHB FBO target incomplete (status=0x{status:x})"));
        }
    }
    Ok((gl_tex, fbo))
}

fn create_linear_2d_texture() -> Result<c_uint, String> {
    let mut tex: c_uint = 0;
    // SAFETY: Context is current.
    unsafe {
        glGenTextures(1, &mut tex);
        if tex == 0 {
            return Err("glGenTextures(2D) returned 0".into());
        }
        glBindTexture(GL_TEXTURE_2D, tex);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
        glBindTexture(GL_TEXTURE_2D, 0);
    }
    Ok(tex)
}

fn destroy_ext_entry(
    ctx: &EglRecordableContext,
    entry: &CachedExternalImage,
    context_current: bool,
) {
    // SAFETY: `destroy_image` is display-scoped; `glDeleteTextures` runs only when current.
    unsafe {
        if context_current {
            glDeleteTextures(1, &entry.gl_tex);
        }
        ctx.destroy_image(entry.egl_image);
    }
}

fn destroy_fbo_entry(ctx: &EglRecordableContext, entry: &CachedFboTarget, context_current: bool) {
    // SAFETY: `destroy_image` is display-scoped; GL deletions run only when current.
    unsafe {
        if context_current {
            glDeleteFramebuffers(1, &entry.fbo);
            glDeleteTextures(1, &entry.gl_tex);
        }
        ctx.destroy_image(entry.egl_image);
    }
}
