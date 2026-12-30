//! Shared GLES3 single-pass blitter on [`asl_ndk_compat::egl::EglRecordableContext`] supporting:
//! - Path A: External AHB (`samplerExternalOES`) -> `EGLSurface` (rotation/mirror/crop/Y-flip,
//!   GPU `eglWaitSyncKHR`, native `release_fence` created **after `glDrawArrays` and before
//!   `eglSwapBuffers`**).
//! - Path B: CPU `NV12` (`GL_R8` + `GL_RG8`, BT.601/BT.709) & 32bpp `ABGR32`/`XBGR32`/`ARGB32`/
//!   `XRGB32`/`RGBA32`/`RGBX32` (`GL_RGBA` + swizzle) -> `EGLSurface`.
//! - Path C: External AHB -> Target upright AHB via FBO (`EGLImageKHR` -> `GL_TEXTURE_2D` -> FBO)
//!   returning GPU native `acquire_fence` / `release_fence` FDs.

#[cfg(target_os = "android")]
mod cache;
#[cfg(target_os = "android")]
mod shaders;
mod transform;

pub use transform::{
    BlitRotation, BlitTransform, ColorMatrix, CpuRgbaFormat, build_uv_matrix,
    compute_aspect_crop_norm,
};

#[cfg(target_os = "android")]
mod android_blitter {
    use std::ffi::c_int;
    use std::os::fd::OwnedFd;

    use asl_ndk_compat::ahb::OwnedAhb;
    use asl_ndk_compat::egl::{
        EGL_NO_SURFACE, EglRecordableContext, EglSurface, GL_FRAMEBUFFER, GL_TEXTURE_2D,
        GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE0, GL_TEXTURE1, glActiveTexture, glBindFramebuffer,
        glBindTexture, glFinish, glUniform1i, glUniform4f, glUniformMatrix4fv, glUseProgram,
        glViewport,
    };
    use rustix::io::fcntl_dupfd_cloexec;

    use super::cache::{AhbCacheKey, BlitterCache};
    use super::shaders::{BlitShaders, draw_fullscreen_triangle};
    use super::transform::{BlitTransform, ColorMatrix, CpuRgbaFormat, build_uv_matrix};

    /// Borrowed CPU NV12 planes (`Y` + interleaved `UV`) for Path B upload.
    #[derive(Clone, Copy, Debug)]
    pub struct CpuNv12Frame<'a> {
        pub y: &'a [u8],
        pub stride_y: usize,
        pub uv: &'a [u8],
        pub stride_uv: usize,
        pub width: u32,
        pub height: u32,
    }

    /// Borrowed CPU 32bpp RGBA/BGRA/ARGB frame for Path B upload.
    #[derive(Clone, Copy, Debug)]
    pub struct CpuRgbaFrame<'a> {
        pub data: &'a [u8],
        pub stride_bytes: usize,
        pub width: u32,
        pub height: u32,
        pub format: CpuRgbaFormat,
    }

    /// Native fence FDs returned by Path C ([`EglBlitter::blit_ahb_to_ahb`]).
    #[derive(Debug)]
    pub struct AhbBlitFences {
        /// Fence signaling when writes to `dst_ahb` have completed (pass downstream as acquire fence).
        pub dst_acquire_fence: Option<OwnedFd>,
        /// Independent duplicate signaling when reads from `src_ahb` have completed.
        pub src_release_fence: Option<OwnedFd>,
    }

    /// Shared GLES3 single-pass blitter owning an [`EglRecordableContext`], compiled shader
    /// programs, persistent CPU upload textures, and LRU-bounded `EGLImageKHR` caches.
    pub struct EglBlitter {
        ctx: EglRecordableContext,
        shaders: BlitShaders,
        cache: BlitterCache,
    }

    impl EglBlitter {
        /// Creates a new [`EglRecordableContext`] and initializes all blitter shaders.
        pub fn create() -> Result<Self, String> {
            Self::new(EglRecordableContext::new()?)
        }

        /// Wraps an already-initialized [`EglRecordableContext`] and compiles all blitter shaders.
        pub fn new(ctx: EglRecordableContext) -> Result<Self, String> {
            ctx.make_current_surfaceless()?;
            let shaders = BlitShaders::compile()?;
            Ok(Self {
                ctx,
                shaders,
                cache: BlitterCache::default(),
            })
        }

        pub fn context(&self) -> &EglRecordableContext {
            &self.ctx
        }

        pub fn cached_image_count(&self) -> usize {
            self.cache.image_count()
        }

        /// Explicitly evicts any cached external-OES or FBO `EGLImageKHR` entries for `key`.
        pub fn evict(&mut self, key: AhbCacheKey) {
            self.cache.evict(&self.ctx, key);
        }

        /// Destroys all cached `EGLImageKHR` textures and FBO attachments.
        pub fn clear(&mut self) {
            self.cache.clear(&self.ctx);
        }

        /// **Path A**: Blits an external `AHardwareBuffer` (`samplerExternalOES`) onto `surface`
        /// with `transform`, waiting on `acquire_fence` via GPU `eglWaitSyncKHR`.
        ///
        /// Creates and returns the native `release_fence` **after `glDrawArrays` and before
        /// `eglSwapBuffers`** so the producer can safely reuse `src_ahb` as soon as the GPU
        /// finishes reading it.
        /// # Safety
        /// `surface` must be a live `EGLSurface` created on `self.context().display()`.
        #[allow(
            clippy::too_many_arguments,
            reason = "explicit blit target, geometry, transform, fence, and timestamp"
        )]
        pub unsafe fn blit_ahb_to_surface(
            &mut self,
            surface: EglSurface,
            dst_w: i32,
            dst_h: i32,
            src_ahb: &OwnedAhb,
            acquire_fence: Option<OwnedFd>,
            transform: BlitTransform,
            pts_ns: Option<i64>,
        ) -> Result<Option<OwnedFd>, String> {
            if surface == EGL_NO_SURFACE || dst_w <= 0 || dst_h <= 0 {
                return Err(format!("invalid Path A surface/size ({dst_w}x{dst_h})"));
            }
            // SAFETY: Caller guarantees `surface` belongs to `self.ctx.display()`.
            unsafe { self.ctx.make_current(surface)? };
            if let Some(fence) = acquire_fence {
                self.ctx.wait_native_fence_fd(fence)?;
            }
            let gl_tex = self.cache.get_or_import_external(&self.ctx, src_ahb)?;
            let uv_mat = build_uv_matrix(transform);

            // SAFETY: Context and target window surface are current; FBO 0 renders to `surface`.
            unsafe {
                glBindFramebuffer(GL_FRAMEBUFFER, 0);
                glViewport(0, 0, dst_w, dst_h);
                glUseProgram(self.shaders.ext_oes.program);
                glUniformMatrix4fv(self.shaders.ext_oes.u_tex_matrix, 1, 0, uv_mat.as_ptr());
                glActiveTexture(GL_TEXTURE0);
                glBindTexture(GL_TEXTURE_EXTERNAL_OES, gl_tex);
                glUniform1i(self.shaders.ext_oes.u_tex, 0);
                draw_fullscreen_triangle(
                    self.shaders.empty_vao,
                    self.shaders.ext_oes.u_fbo_y_flip,
                    false,
                );
                glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);
                glUseProgram(0);
            }

            // CRITICAL: Create release fence AFTER `glDrawArrays` and BEFORE `eglSwapBuffers`.
            let release_fence = if self.ctx.has_native_fence() {
                Some(self.ctx.create_native_fence_fd()?)
            } else {
                // SAFETY: Context is current; ensure readback finishes before returning None.
                unsafe { glFinish() };
                None
            };

            if let Some(ts) = pts_ns {
                // SAFETY: Caller guarantees `surface` is a live current surface on `self.ctx`.
                unsafe { self.ctx.set_presentation_time(surface, ts)? };
            }
            // SAFETY: Caller guarantees `surface` is a live current surface on `self.ctx`.
            unsafe { self.ctx.swap_buffers(surface)? };
            Ok(release_fence)
        }

        /// **Path B (NV12)**: Uploads CPU NV12 (`GL_R8` Y + `GL_RG8` UV with
        /// `GL_UNPACK_ALIGNMENT = 1` and `GL_UNPACK_ROW_LENGTH`) and converts via BT.601/BT.709
        /// matrix onto `surface` in a single pass.
        ///
        /// # Safety
        /// `surface` must be a live `EGLSurface` created on `self.context().display()`.
        #[allow(
            clippy::too_many_arguments,
            reason = "explicit surface, geometry, frame, transform, color matrix, and timestamp"
        )]
        pub unsafe fn blit_nv12_to_surface(
            &mut self,
            surface: EglSurface,
            dst_w: i32,
            dst_h: i32,
            frame: CpuNv12Frame<'_>,
            transform: BlitTransform,
            color_matrix: ColorMatrix,
            pts_ns: Option<i64>,
        ) -> Result<(), String> {
            if surface == EGL_NO_SURFACE || dst_w <= 0 || dst_h <= 0 {
                return Err(format!(
                    "invalid Path B NV12 surface/size ({dst_w}x{dst_h})"
                ));
            }
            validate_nv12_frame(&frame)?;
            // SAFETY: Caller guarantees `surface` belongs to `self.ctx.display()`.
            unsafe { self.ctx.make_current(surface)? };
            self.cache.upload_nv12(&frame)?;

            let uv_mat = build_uv_matrix(transform);
            let (yuv_off, yuv_mat) = color_matrix.shader_uniforms();
            // SAFETY: Context and window surface are current; both NV12 textures are initialized.
            unsafe {
                glBindFramebuffer(GL_FRAMEBUFFER, 0);
                glViewport(0, 0, dst_w, dst_h);
                glUseProgram(self.shaders.nv12.program);
                glUniformMatrix4fv(self.shaders.nv12.u_tex_matrix, 1, 0, uv_mat.as_ptr());
                glUniform4f(
                    self.shaders.nv12.u_yuv_offset,
                    yuv_off[0],
                    yuv_off[1],
                    yuv_off[2],
                    yuv_off[3],
                );
                glUniformMatrix4fv(self.shaders.nv12.u_yuv_matrix, 1, 0, yuv_mat.as_ptr());
                glActiveTexture(GL_TEXTURE0);
                glBindTexture(GL_TEXTURE_2D, self.cache.nv12_y_tex);
                glUniform1i(self.shaders.nv12.u_tex_y, 0);
                glActiveTexture(GL_TEXTURE1);
                glBindTexture(GL_TEXTURE_2D, self.cache.nv12_uv_tex);
                glUniform1i(self.shaders.nv12.u_tex_uv, 1);
                draw_fullscreen_triangle(
                    self.shaders.empty_vao,
                    self.shaders.nv12.u_fbo_y_flip,
                    false,
                );
                glBindTexture(GL_TEXTURE_2D, 0);
                glActiveTexture(GL_TEXTURE0);
                glBindTexture(GL_TEXTURE_2D, 0);
                glUseProgram(0);
            }

            if let Some(ts) = pts_ns {
                // SAFETY: Caller guarantees `surface` is a live current surface on `self.ctx`.
                unsafe { self.ctx.set_presentation_time(surface, ts)? };
            }
            // SAFETY: Caller guarantees `surface` is a live current surface on `self.ctx`.
            unsafe { self.ctx.swap_buffers(surface) }
        }

        /// **Path B (32bpp RGBA/BGRA/ARGB)**: Uploads CPU 32bpp pixels (`GL_RGBA` with
        /// `GL_UNPACK_ALIGNMENT = 1` and `GL_UNPACK_ROW_LENGTH`) with single-pass swizzle onto
        /// `surface`.
        ///
        /// # Safety
        /// `surface` must be a live `EGLSurface` created on `self.context().display()`.
        pub unsafe fn blit_rgba_to_surface(
            &mut self,
            surface: EglSurface,
            dst_w: i32,
            dst_h: i32,
            frame: CpuRgbaFrame<'_>,
            transform: BlitTransform,
            pts_ns: Option<i64>,
        ) -> Result<(), String> {
            if surface == EGL_NO_SURFACE || dst_w <= 0 || dst_h <= 0 {
                return Err(format!(
                    "invalid Path B RGBA surface/size ({dst_w}x{dst_h})"
                ));
            }
            validate_rgba_frame(&frame)?;
            // SAFETY: Caller guarantees `surface` belongs to `self.ctx.display()`.
            unsafe { self.ctx.make_current(surface)? };
            self.cache.upload_rgba(&frame)?;

            let uv_mat = build_uv_matrix(transform);
            // SAFETY: Context and window surface are current; `rgba_tex` is initialized.
            unsafe {
                glBindFramebuffer(GL_FRAMEBUFFER, 0);
                glViewport(0, 0, dst_w, dst_h);
                glUseProgram(self.shaders.rgba.program);
                glUniformMatrix4fv(self.shaders.rgba.u_tex_matrix, 1, 0, uv_mat.as_ptr());
                glUniform1i(self.shaders.rgba.u_swizzle_mode, frame.format as c_int);
                glActiveTexture(GL_TEXTURE0);
                glBindTexture(GL_TEXTURE_2D, self.cache.rgba_tex);
                glUniform1i(self.shaders.rgba.u_tex, 0);
                draw_fullscreen_triangle(
                    self.shaders.empty_vao,
                    self.shaders.rgba.u_fbo_y_flip,
                    false,
                );
                glBindTexture(GL_TEXTURE_2D, 0);
                glUseProgram(0);
            }

            if let Some(ts) = pts_ns {
                // SAFETY: Caller guarantees `surface` is a live current surface on `self.ctx`.
                unsafe { self.ctx.set_presentation_time(surface, ts)? };
            }
            // SAFETY: Caller guarantees `surface` is a live current surface on `self.ctx`.
            unsafe { self.ctx.swap_buffers(surface) }
        }

        /// **Path C**: Blits an external `src_ahb` into a target `dst_ahb` via FBO
        /// (`EGLImageKHR` -> `GL_TEXTURE_2D` -> `GL_FRAMEBUFFER`), returning GPU native fence FDs
        /// signaling completion of both the write to `dst_ahb` and read of `src_ahb`.
        #[allow(
            clippy::too_many_arguments,
            reason = "explicit source/dest AHBs, fences, dimensions, and transform"
        )]
        pub fn blit_ahb_to_ahb(
            &mut self,
            src_ahb: &OwnedAhb,
            src_acquire_fence: Option<OwnedFd>,
            dst_ahb: &OwnedAhb,
            dst_release_fence: Option<OwnedFd>,
            dst_w: i32,
            dst_h: i32,
            transform: BlitTransform,
        ) -> Result<AhbBlitFences, String> {
            if dst_w <= 0 || dst_h <= 0 {
                return Err(format!("invalid Path C target size ({dst_w}x{dst_h})"));
            }
            self.ctx.make_current_surfaceless()?;
            if let Some(fence) = src_acquire_fence {
                self.ctx.wait_native_fence_fd(fence)?;
            }
            if let Some(fence) = dst_release_fence {
                self.ctx.wait_native_fence_fd(fence)?;
            }

            let src_tex = self.cache.get_or_import_external(&self.ctx, src_ahb)?;
            let target_fbo = self.cache.get_or_create_fbo_target(&self.ctx, dst_ahb)?;
            let uv_mat = build_uv_matrix(transform);

            // SAFETY: Surfaceless context is current; `target_fbo` and `src_tex` are valid.
            unsafe {
                glBindFramebuffer(GL_FRAMEBUFFER, target_fbo);
                glViewport(0, 0, dst_w, dst_h);
                glUseProgram(self.shaders.ext_oes.program);
                glUniformMatrix4fv(self.shaders.ext_oes.u_tex_matrix, 1, 0, uv_mat.as_ptr());
                glActiveTexture(GL_TEXTURE0);
                glBindTexture(GL_TEXTURE_EXTERNAL_OES, src_tex);
                glUniform1i(self.shaders.ext_oes.u_tex, 0);
                draw_fullscreen_triangle(
                    self.shaders.empty_vao,
                    self.shaders.ext_oes.u_fbo_y_flip,
                    true,
                );
                glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);
                glUseProgram(0);
                glBindFramebuffer(GL_FRAMEBUFFER, 0);
            }

            if self.ctx.has_native_fence() {
                let dst_acquire_fence = self.ctx.create_native_fence_fd()?;
                let src_release_fence = fcntl_dupfd_cloexec(&dst_acquire_fence, 0)
                    .map_err(|err| format!("dup src_release_fence failed: {err}"))?;
                Ok(AhbBlitFences {
                    dst_acquire_fence: Some(dst_acquire_fence),
                    src_release_fence: Some(src_release_fence),
                })
            } else {
                // SAFETY: Context is current; wait for GPU completion when fences are absent.
                unsafe { glFinish() };
                Ok(AhbBlitFences {
                    dst_acquire_fence: None,
                    src_release_fence: None,
                })
            }
        }
    }

    impl Drop for EglBlitter {
        fn drop(&mut self) {
            self.clear();
            if self.ctx.make_current_surfaceless().is_ok() {
                self.shaders.destroy();
                self.cache.destroy_cpu_textures();
            }
        }
    }

    fn validate_nv12_frame(frame: &CpuNv12Frame<'_>) -> Result<(), String> {
        let w = frame.width as usize;
        let h = frame.height as usize;
        if w == 0 || h == 0 {
            return Err(format!("empty NV12 frame {w}x{h}"));
        }
        let uv_w = w.div_ceil(2);
        let uv_h = h.div_ceil(2);
        let uv_row = uv_w * 2;
        if frame.stride_y < w || frame.stride_uv < uv_row || !frame.stride_uv.is_multiple_of(2) {
            return Err(format!(
                "invalid NV12 strides y={} uv={} for {w}x{h}",
                frame.stride_y, frame.stride_uv
            ));
        }
        let y_need = (h - 1)
            .checked_mul(frame.stride_y)
            .and_then(|v| v.checked_add(w))
            .ok_or_else(|| "NV12 Y plane size overflow".to_owned())?;
        let uv_need = (uv_h - 1)
            .checked_mul(frame.stride_uv)
            .and_then(|v| v.checked_add(uv_row))
            .ok_or_else(|| "NV12 UV plane size overflow".to_owned())?;
        if frame.y.len() < y_need || frame.uv.len() < uv_need {
            return Err(format!(
                "NV12 buffer too small: y={} (need {y_need}), uv={} (need {uv_need})",
                frame.y.len(),
                frame.uv.len()
            ));
        }
        Ok(())
    }

    fn validate_rgba_frame(frame: &CpuRgbaFrame<'_>) -> Result<(), String> {
        let w = frame.width as usize;
        let h = frame.height as usize;
        if w == 0 || h == 0 {
            return Err(format!("empty RGBA frame {w}x{h}"));
        }
        let row_bytes = w
            .checked_mul(4)
            .ok_or_else(|| "RGBA row byte size overflow".to_owned())?;
        if frame.stride_bytes < row_bytes || !frame.stride_bytes.is_multiple_of(4) {
            return Err(format!(
                "invalid RGBA stride {} for {w}x{h}",
                frame.stride_bytes
            ));
        }
        let need = (h - 1)
            .checked_mul(frame.stride_bytes)
            .and_then(|v| v.checked_add(row_bytes))
            .ok_or_else(|| "RGBA plane size overflow".to_owned())?;
        if frame.data.len() < need {
            return Err(format!(
                "RGBA buffer too small: {} < {need}",
                frame.data.len()
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "android")]
pub use android_blitter::{AhbBlitFences, CpuNv12Frame, CpuRgbaFrame, EglBlitter};
#[cfg(target_os = "android")]
pub use cache::{AhbCacheKey, AhbEglImageCache, AhbFboAttachment, CachedAhbTexture};
#[cfg(target_os = "android")]
pub use shaders::{compile_program, compile_shader};
