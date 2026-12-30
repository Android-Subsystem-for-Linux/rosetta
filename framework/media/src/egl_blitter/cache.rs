//! Shared LRU-bounded `EGLImageKHR` external-OES cache (with API 29-30 pointer-ABA pinning),
//! AHB FBO attachment helper, and persistent CPU upload textures for [`super::EglBlitter`] and
//! `NativeEglPresenter`.

use std::collections::HashMap;
use std::ffi::{c_int, c_uint};

use asl_ndk_compat::ahb::OwnedAhb;
use asl_ndk_compat::egl::{
    EglApi, EglDisplay, EglImageKhr, EglRecordableContext, GL_CLAMP_TO_EDGE, GL_COLOR_ATTACHMENT0,
    GL_FRAMEBUFFER, GL_FRAMEBUFFER_COMPLETE, GL_LINEAR, GL_R8, GL_RED, GL_RG, GL_RG8, GL_RGBA,
    GL_TEXTURE_2D, GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_TEXTURE_MIN_FILTER,
    GL_TEXTURE_WRAP_S, GL_TEXTURE_WRAP_T, GL_UNPACK_ALIGNMENT, GL_UNPACK_ROW_LENGTH,
    GL_UNSIGNED_BYTE, create_egl_image_from_ahb, destroy_egl_image, glBindFramebuffer,
    glBindTexture, glCheckFramebufferStatus, glDeleteFramebuffers, glDeleteTextures,
    glFramebufferTexture2D, glGenFramebuffers, glGenTextures, glPixelStorei, glTexImage2D,
    glTexParameteri, glTexSubImage2D,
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

/// Cached external-OES texture handle and immutable AHB pixel dimensions returned by
/// [`AhbEglImageCache::get_or_import`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedAhbTexture {
    pub gl_tex: c_uint,
    pub width: u32,
    pub height: u32,
}

struct CachedExternalImage {
    egl_image: EglImageKhr,
    gl_tex: c_uint,
    width: u32,
    height: u32,
    last_seq: u64,
    /// Retains a `+1` ref on API 29-30 (`AHardwareBuffer_getId` unavailable) so the cached
    /// `AHardwareBuffer*` address cannot be freed and reused by a different buffer (pointer ABA).
    _pinned_ahb: Option<OwnedAhb>,
}

/// Reusable LRU-bounded `AHardwareBuffer` -> `EGLImageKHR` -> `GL_TEXTURE_EXTERNAL_OES` cache
/// with API 29-30 pointer-ABA protection (`_pinned_ahb`) and API 31+ `AHardwareBuffer_getId` keys.
pub struct AhbEglImageCache {
    entries: HashMap<AhbCacheKey, CachedExternalImage>,
    seq: u64,
    max_entries: usize,
}

impl Default for AhbEglImageCache {
    fn default() -> Self {
        Self::new(MAX_IMAGE_CACHE)
    }
}

impl AhbEglImageCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            seq: 0,
            max_entries: max_entries.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn contains(&self, key: &AhbCacheKey) -> bool {
        self.entries.contains_key(key)
    }

    /// Returns the cached external-OES texture for `ahb`, importing and binding it on miss.
    ///
    /// # Safety
    /// A GLES context belonging to `display` must be current on this thread.
    pub unsafe fn get_or_import(
        &mut self,
        display: EglDisplay,
        api: &EglApi,
        ahb: &OwnedAhb,
    ) -> Result<CachedAhbTexture, String> {
        let key = AhbCacheKey::from_ahb(ahb);
        let seq = self.next_seq();
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.last_seq = seq;
            return Ok(CachedAhbTexture {
                gl_tex: entry.gl_tex,
                width: entry.width,
                height: entry.height,
            });
        }
        if self.entries.len() >= self.max_entries
            && let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_seq)
                .map(|(&k, _)| k)
            && let Some(evicted) = self.entries.remove(&oldest)
        {
            // SAFETY: Caller guarantees context on `display` is current.
            unsafe { destroy_ext_entry(display, api, &evicted, true) };
        }

        let desc = ahb.describe();
        let width = desc.width.max(1);
        let height = desc.height.max(1);
        // SAFETY: `display` is an initialized `EGLDisplay`.
        let egl_image = unsafe { create_egl_image_from_ahb(display, api, ahb)? };
        let mut gl_tex: c_uint = 0;
        // SAFETY: Context is current; binding external AHB `EGLImageKHR` to `GL_TEXTURE_EXTERNAL_OES`.
        unsafe {
            glGenTextures(1, &mut gl_tex);
            if gl_tex == 0 {
                destroy_egl_image(display, api, egl_image);
                return Err("glGenTextures(EXTERNAL_OES) returned 0".into());
            }
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, gl_tex);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (api.gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_EXTERNAL_OES, egl_image);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);
        }
        self.entries.insert(
            key,
            CachedExternalImage {
                egl_image,
                gl_tex,
                width,
                height,
                last_seq: seq,
                _pinned_ahb: key.id.is_none().then(|| ahb.clone()),
            },
        );
        Ok(CachedAhbTexture {
            gl_tex,
            width,
            height,
        })
    }

    /// Evicts `key` if present, destroying its GL texture (when `context_current`) and `EGLImageKHR`.
    ///
    /// # Safety
    /// `display` must be the initialized `EGLDisplay` owning cached entries; `context_current`
    /// must be `true` only when a GLES context on `display` is current on this thread.
    pub unsafe fn evict(
        &mut self,
        display: EglDisplay,
        api: &EglApi,
        key: AhbCacheKey,
        context_current: bool,
    ) -> bool {
        let Some(entry) = self.entries.remove(&key) else {
            return false;
        };
        // SAFETY: Caller guarantees `display` and `context_current` preconditions.
        unsafe { destroy_ext_entry(display, api, &entry, context_current) };
        true
    }

    /// Destroys every cached entry.
    ///
    /// # Safety
    /// `display` must be the initialized `EGLDisplay` owning cached entries; `context_current`
    /// must be `true` only when a GLES context on `display` is current on this thread.
    pub unsafe fn clear(&mut self, display: EglDisplay, api: &EglApi, context_current: bool) {
        let entries: Vec<CachedExternalImage> = self.entries.drain().map(|(_, v)| v).collect();
        for entry in entries {
            // SAFETY: Caller guarantees `display` and `context_current` preconditions.
            unsafe { destroy_ext_entry(display, api, &entry, context_current) };
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }
}

/// Render-target `EGLImageKHR` + `GL_TEXTURE_2D` + `GL_FRAMEBUFFER` bound to an [`OwnedAhb`].
pub struct AhbFboAttachment {
    pub egl_image: EglImageKhr,
    pub gl_tex: c_uint,
    pub fbo: c_uint,
}

impl AhbFboAttachment {
    /// Imports `ahb` into an `EGLImageKHR`, binds it to a `GL_TEXTURE_2D`, attaches it to a
    /// `GL_FRAMEBUFFER`, and validates `GL_FRAMEBUFFER_COMPLETE`.
    ///
    /// # Safety
    /// A GLES context belonging to `display` must be current on this thread.
    pub unsafe fn create(
        display: EglDisplay,
        api: &EglApi,
        ahb: &OwnedAhb,
    ) -> Result<Self, String> {
        // SAFETY: `display` is an initialized `EGLDisplay`.
        let egl_image = unsafe { create_egl_image_from_ahb(display, api, ahb)? };
        let mut gl_tex: c_uint = 0;
        let mut fbo: c_uint = 0;
        // SAFETY: Context is current; attaching `egl_image` to `GL_TEXTURE_2D` + FBO.
        unsafe {
            glGenTextures(1, &mut gl_tex);
            if gl_tex == 0 {
                destroy_egl_image(display, api, egl_image);
                return Err("glGenTextures(FBO target) returned 0".into());
            }
            glBindTexture(GL_TEXTURE_2D, gl_tex);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (api.gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_2D, egl_image);

            glGenFramebuffers(1, &mut fbo);
            if fbo == 0 {
                glBindTexture(GL_TEXTURE_2D, 0);
                glDeleteTextures(1, &gl_tex);
                destroy_egl_image(display, api, egl_image);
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
                destroy_egl_image(display, api, egl_image);
                return Err(format!("AHB FBO target incomplete (status=0x{status:x})"));
            }
        }
        Ok(Self {
            egl_image,
            gl_tex,
            fbo,
        })
    }

    /// Destroys the FBO and texture (when `context_current`) and the backing `EGLImageKHR`.
    ///
    /// # Safety
    /// `display` must be the initialized `EGLDisplay` owning this attachment; `context_current`
    /// must be `true` only when a GLES context on `display` is current on this thread.
    pub unsafe fn destroy(&self, display: EglDisplay, api: &EglApi, context_current: bool) {
        // SAFETY: `destroy_egl_image` is display-scoped; GL deletions run only when current.
        unsafe {
            if context_current {
                glDeleteFramebuffers(1, &self.fbo);
                glDeleteTextures(1, &self.gl_tex);
            }
            destroy_egl_image(display, api, self.egl_image);
        }
    }
}

struct CachedFboTarget {
    attachment: AhbFboAttachment,
    last_seq: u64,
    _pinned_ahb: Option<OwnedAhb>,
}

#[derive(Default)]
pub(super) struct BlitterCache {
    ext: AhbEglImageCache,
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
        let has_ext = self.ext.contains(&key);
        let fbo = self.fbo.remove(&key);
        if !has_ext && fbo.is_none() {
            return;
        }
        let current = ctx.make_current_surfaceless().is_ok();
        // SAFETY: `ctx.display()` owns all cached entries; `current` reflects make_current status.
        unsafe {
            self.ext.evict(ctx.display(), ctx.api(), key, current);
            if let Some(entry) = fbo {
                entry.attachment.destroy(ctx.display(), ctx.api(), current);
            }
        }
    }

    pub(super) fn clear(&mut self, ctx: &EglRecordableContext) {
        if self.ext.is_empty() && self.fbo.is_empty() {
            return;
        }
        let current = ctx.make_current_surfaceless().is_ok();
        // SAFETY: `ctx.display()` owns all cached entries; `current` reflects make_current status.
        unsafe {
            self.ext.clear(ctx.display(), ctx.api(), current);
            for (_, entry) in self.fbo.drain() {
                entry.attachment.destroy(ctx.display(), ctx.api(), current);
            }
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
        // SAFETY: Caller made `ctx` current on this thread.
        let cached = unsafe { self.ext.get_or_import(ctx.display(), ctx.api(), ahb)? };
        Ok(cached.gl_tex)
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
            return Ok(entry.attachment.fbo);
        }
        if self.fbo.len() >= MAX_IMAGE_CACHE
            && let Some(oldest) = self
                .fbo
                .iter()
                .min_by_key(|(_, v)| v.last_seq)
                .map(|(&k, _)| k)
            && let Some(evicted) = self.fbo.remove(&oldest)
        {
            // SAFETY: Caller made `ctx` current on this thread.
            unsafe {
                evicted.attachment.destroy(ctx.display(), ctx.api(), true);
            }
        }

        // SAFETY: Caller made `ctx` current on this thread.
        let attachment = unsafe { AhbFboAttachment::create(ctx.display(), ctx.api(), ahb)? };
        let fbo = attachment.fbo;
        self.fbo.insert(
            key,
            CachedFboTarget {
                attachment,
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

unsafe fn destroy_ext_entry(
    display: EglDisplay,
    api: &EglApi,
    entry: &CachedExternalImage,
    context_current: bool,
) {
    // SAFETY: `destroy_egl_image` is display-scoped; `glDeleteTextures` runs only when current.
    unsafe {
        if context_current {
            glDeleteTextures(1, &entry.gl_tex);
        }
        destroy_egl_image(display, api, entry.egl_image);
    }
}
