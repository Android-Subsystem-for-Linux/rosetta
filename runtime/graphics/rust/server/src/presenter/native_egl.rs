//! Tier 2 single-pass native EGL / GLES 3.2 hardware presenter (Tier 1 >8-layer /
//! non-SurfaceFlinger offscreen AHB fallback composer and `debug.asl.presenter=egl` override).

use std::collections::HashMap;
use std::ffi::{c_int, c_uint};
use std::os::fd::OwnedFd;
use std::ptr::NonNull;
use std::sync::Arc;

use asl_ndk_compat::ahb::OwnedAhb;
use asl_ndk_compat::egl::*;
use log::{error, info, warn};

use crate::bridge::{ASL_BLEND_NONE, AslComposeLayer, FrameResult};
use crate::imported_ahb::ExternalLeasePin;
use crate::pixel::is_opaque_fourcc;
use crate::viewport::apply_viewport_layers;

use super::ahb_2d::{Native2dStore, acquire_layer_ahb};
pub use super::egl_shader::ComposedAhbFrame;
use super::egl_shader::{
    OffscreenRing, ShaderProgram, compile_program, create_draw_done_fence,
    create_egl_image_for_ahb, wait_acquire_fence_on_gpu,
};
use super::{FramePresenter, FrameResultFn, PresentOutcome, PresentTarget, PresenterTier};

const MAX_IMAGE_CACHE: usize = 64;

struct CachedImage {
    ahb_raw_ptr: usize,
    egl_image: EglImageKhr,
    gl_tex: c_uint,
    width: u32,
    height: u32,
    last_seq: u64,
}

pub struct NativeEglPresenter {
    api: &'static EglApi,
    ahb_2d: Arc<Native2dStore>,
    egl: EglPbufferContext,
    window_surface: EglSurface,
    shader: ShaderProgram,
    has_native_fence: bool,
    image_cache: HashMap<u32, CachedImage>,
    offscreen: OffscreenRing,
}

impl NativeEglPresenter {
    pub fn new(ahb_2d: Arc<Native2dStore>) -> Result<Self, String> {
        let api = EglApi::load()?;
        let egl = EglPbufferContext::new(EGL_WINDOW_BIT | EGL_PBUFFER_BIT)?;
        let shader = compile_program()?;

        // SAFETY: `egl.display()` was initialized by `EglPbufferContext::new`.
        let has_native_fence =
            unsafe { has_egl_extension(egl.display(), "EGL_ANDROID_native_fence_sync") }
                && api.egl_create_sync_khr.is_some()
                && api.egl_destroy_sync_khr.is_some()
                && api.egl_wait_sync_khr.is_some()
                && api.egl_dup_native_fence_fd.is_some();

        Ok(Self {
            api,
            ahb_2d,
            egl,
            window_surface: EGL_NO_SURFACE,
            shader,
            has_native_fence,
            image_cache: HashMap::new(),
            offscreen: OffscreenRing::default(),
        })
    }

    fn make_current(&self, surface: EglSurface) -> Result<(), String> {
        self.egl.make_current(surface)
    }

    fn destroy_cached_image(&self, img: &CachedImage, context_current: bool) {
        // SAFETY: `eglDestroyImageKHR` is display-scoped; `glDeleteTextures` runs only when current.
        unsafe {
            if context_current {
                glDeleteTextures(1, &img.gl_tex);
            }
            (self.api.egl_destroy_image_khr)(self.egl.display(), img.egl_image);
        }
    }

    fn clear_image_cache(&mut self) {
        let current = self.make_current(self.egl.pbuffer()).is_ok();
        let entries: Vec<CachedImage> = self.image_cache.drain().map(|(_, v)| v).collect();
        for img in entries {
            self.destroy_cached_image(&img, current);
        }
    }

    fn clear_offscreen_ring(&mut self) {
        let current = self.make_current(self.egl.pbuffer()).is_ok();
        self.offscreen.clear(self.api, self.egl.display(), current);
    }

    fn get_or_import_texture(
        &mut self,
        cb_handle: u32,
        ahb: &OwnedAhb,
        seq: u64,
    ) -> Option<(c_uint, u32, u32)> {
        let raw_ptr = ahb.as_ptr() as usize;

        if let Some(entry) = self.image_cache.get_mut(&cb_handle)
            && entry.ahb_raw_ptr == raw_ptr
        {
            entry.last_seq = seq;
            return Some((entry.gl_tex, entry.width, entry.height));
        }
        if let Some(stale) = self.image_cache.remove(&cb_handle) {
            self.destroy_cached_image(&stale, true);
        }

        if self.image_cache.len() >= MAX_IMAGE_CACHE
            && let Some(oldest_key) = self
                .image_cache
                .iter()
                .min_by_key(|(_, v)| v.last_seq)
                .map(|(&k, _)| k)
            && let Some(evicted) = self.image_cache.remove(&oldest_key)
        {
            self.destroy_cached_image(&evicted, true);
        }

        let desc = ahb.describe();
        let egl_image = match create_egl_image_for_ahb(self.api, self.egl.display(), ahb) {
            Ok(img) => img,
            Err(err) => {
                warn!("EGLImage import failed for cb={cb_handle}: {err}");
                return None;
            }
        };

        let mut gl_tex: c_uint = 0;
        // SAFETY: Context is current; binding external AHB EGLImage to GL_TEXTURE_EXTERNAL_OES.
        unsafe {
            glGenTextures(1, &mut gl_tex);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, gl_tex);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            glTexParameteri(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            (self.api.gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_EXTERNAL_OES, egl_image);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);
        }

        self.image_cache.insert(
            cb_handle,
            CachedImage {
                ahb_raw_ptr: raw_ptr,
                egl_image,
                gl_tex,
                width: desc.width.max(1),
                height: desc.height.max(1),
                last_seq: seq,
            },
        );
        Some((gl_tex, desc.width.max(1), desc.height.max(1)))
    }

    fn bind_layer_source(
        &mut self,
        seq: u64,
        layer: &AslComposeLayer,
        ahb: &OwnedAhb,
    ) -> Option<(f32, f32, f32, f32)> {
        let (gl_tex, buf_w, buf_h) = self.get_or_import_texture(layer.cb_handle, ahb, seq)?;
        let bw = buf_w as f32;
        let bh = buf_h as f32;
        let u0 = (layer.src_left / bw).clamp(0.0, 1.0);
        let v0 = (layer.src_top / bh).clamp(0.0, 1.0);
        let u1 = (layer.src_right / bw).clamp(0.0, 1.0);
        let v1 = (layer.src_bottom / bh).clamp(0.0, 1.0);
        let force_opaque =
            i32::from(layer.blend_mode == ASL_BLEND_NONE || is_opaque_fourcc(layer.drm_fourcc));
        let swizzle_rb = i32::from(self.ahb_2d.needs_rb_swizzle(layer.cb_handle));
        // SAFETY: Binding layer external texture and uniforms on current context.
        unsafe {
            glActiveTexture(GL_TEXTURE0);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, gl_tex);
            glUniform1i(self.shader.u_force_opaque, force_opaque);
            glUniform1i(self.shader.u_swizzle_rb, swizzle_rb);
        }
        Some((u0, v0, u1, v1))
    }

    fn draw_layer(
        &mut self,
        seq: u64,
        mut layer: AslComposeLayer,
        fb_size: (f32, f32),
        flip_output_y: bool,
        used_pins: &mut Vec<ExternalLeasePin>,
    ) {
        if layer.dst_right <= layer.dst_left || layer.dst_bottom <= layer.dst_top {
            return;
        }
        let Some(acquired) = acquire_layer_ahb(&self.ahb_2d, layer.cb_handle) else {
            return;
        };
        if let Some(crop) = acquired.default_crop {
            let desc = acquired.ahb.describe();
            let (sl, st, sr, sb) = crate::viewport::apply_external_crop(
                (
                    layer.src_left,
                    layer.src_top,
                    layer.src_right,
                    layer.src_bottom,
                ),
                crop,
                (desc.width as i32).max(1),
                (desc.height as i32).max(1),
            );
            layer.src_left = sl;
            layer.src_top = st;
            layer.src_right = sr;
            layer.src_bottom = sb;
        }
        if layer.acquire_fence.is_none() {
            layer.acquire_fence = acquired.default_acquire_fence;
        }
        if let Some(fence) = layer.acquire_fence.take() {
            wait_acquire_fence_on_gpu(self.api, self.egl.display(), self.has_native_fence, fence);
        }

        let (x0, y0, x1, y1) = compute_layer_ndc(&layer, fb_size, flip_output_y);

        let blend = layer.blend_mode != ASL_BLEND_NONE || layer.alpha < 1.0;
        // SAFETY: Setting GL blend state for this layer.
        unsafe {
            if blend {
                glEnable(GL_BLEND);
                glBlendFunc(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
            } else {
                glDisable(GL_BLEND);
            }
            glUniform1f(self.shader.u_alpha, layer.alpha.clamp(0.0, 1.0));
        }

        let Some((u0, v0, u1, v1)) = self.bind_layer_source(seq, &layer, &acquired.ahb) else {
            return;
        };

        let verts: [f32; 16] = [
            x0, y0, u0, v0, x1, y0, u1, v0, x0, y1, u0, v1, x1, y1, u1, v1,
        ];
        let stride = (4 * std::mem::size_of::<f32>()) as c_int;
        // SAFETY: `verts` stays live across `glDrawArrays`; offsets 0 and 2 floats are in bounds.
        unsafe {
            glVertexAttribPointer(
                self.shader.a_pos,
                2,
                GL_FLOAT,
                0,
                stride,
                verts.as_ptr().cast(),
            );
            glVertexAttribPointer(
                self.shader.a_tex,
                2,
                GL_FLOAT,
                0,
                stride,
                verts.as_ptr().add(2).cast(),
            );
            glDrawArrays(GL_TRIANGLE_STRIP, 0, 4);
        }
        if let Some(pin) = acquired.lease_pin {
            used_pins.push(pin);
        }
    }

    fn draw_layers(
        &mut self,
        seq: u64,
        layers: Vec<AslComposeLayer>,
        fb_w: i32,
        fb_h: i32,
        flip_output_y: bool,
    ) -> Option<OwnedFd> {
        let mut used_pins = Vec::new();
        // SAFETY: Context and target framebuffer are bound on the VSYNC thread.
        unsafe {
            glViewport(0, 0, fb_w, fb_h);
            glClearColor(0.0, 0.0, 0.0, 1.0);
            glClear(GL_COLOR_BUFFER_BIT);
            glUseProgram(self.shader.program);
            glUniform1i(self.shader.u_tex, 0);
            glEnableVertexAttribArray(self.shader.a_pos);
            glEnableVertexAttribArray(self.shader.a_tex);
        }

        let fb_size = (fb_w as f32, fb_h as f32);
        for layer in layers {
            self.draw_layer(seq, layer, fb_size, flip_output_y, &mut used_pins);
        }

        // SAFETY: Restoring clean vertex attrib and texture state before creating release fence.
        unsafe {
            glDisableVertexAttribArray(self.shader.a_pos);
            glDisableVertexAttribArray(self.shader.a_tex);
            glBindTexture(GL_TEXTURE_EXTERNAL_OES, 0);
            glUseProgram(0);
        }

        let fence = create_draw_done_fence(self.api, self.egl.display(), self.has_native_fence);
        if !used_pins.is_empty() {
            if let Some(ref draw_fence) = fence {
                for pin in used_pins {
                    if let Ok(dup) = draw_fence.try_clone() {
                        pin.record_release_fence(dup);
                    }
                }
            } else {
                // SAFETY: Context is current; wait for GPU reads to complete before releasing leases.
                unsafe { glFinish() };
                drop(used_pins);
            }
        }
        fence
    }

    /// Composes `layers` in a single GLES pass into a ring-buffered scanout `AHardwareBuffer`.
    /// Used by `SurfaceControlPresenter` when the scene exceeds hardware overlay limits.
    pub fn compose_to_ahb(
        &mut self,
        seq: u64,
        layers: Vec<AslComposeLayer>,
        width: i32,
        height: i32,
    ) -> Result<ComposedAhbFrame, String> {
        self.make_current(self.egl.pbuffer())?;
        let (fbo, out_ahb, target_release_slot) = self.offscreen.acquire_next(
            self.api,
            self.egl.display(),
            self.has_native_fence,
            width,
            height,
        )?;

        // SAFETY: Binding our offscreen FBO on current context.
        unsafe { glBindFramebuffer(GL_FRAMEBUFFER, fbo) };
        let acquire_fence = self.draw_layers(seq, layers, width, height, true);
        // SAFETY: Unbinding offscreen FBO.
        unsafe { glBindFramebuffer(GL_FRAMEBUFFER, 0) };

        Ok(ComposedAhbFrame {
            ahb: out_ahb,
            acquire_fence,
            target_release_slot,
        })
    }
}

impl FramePresenter for NativeEglPresenter {
    fn tier(&self) -> PresenterTier {
        PresenterTier::NativeEgl
    }

    fn attach(
        &mut self,
        window: NonNull<ndk_sys::ANativeWindow>,
        width: i32,
        height: i32,
    ) -> Result<(), String> {
        self.detach();
        let attrs = [EGL_NONE];
        // SAFETY: `window` is a live `ANativeWindow*` kept alive by `VsyncPresenter` until `detach()`.
        let surf = unsafe {
            eglCreateWindowSurface(
                self.egl.display(),
                self.egl.config(),
                window.as_ptr(),
                attrs.as_ptr(),
            )
        };
        if surf == EGL_NO_SURFACE {
            return Err(format!(
                "eglCreateWindowSurface({width}x{height}) failed (err=0x{:x})",
                egl_err()
            ));
        }
        if let Err(err) = self.make_current(surf) {
            // SAFETY: Destroying freshly created surface on failure.
            unsafe { eglDestroySurface(self.egl.display(), surf) };
            return Err(err);
        }
        // Probe after `eglCreateWindowSurface` connects the producer so compositor-populated
        // fields (default size, transform hint, swap-interval bounds) are initialized.
        // SAFETY: `window` is a live `ANativeWindow*` kept alive until `detach()`.
        let metrics = unsafe { asl_ndk_compat::window::probe_window_metrics(window) };
        // AChoreographer already paces frames to VSYNC; request 0 clamped to the window's
        // supported swap-interval range.
        let swap_interval = asl_ndk_compat::window::clamp_swap_interval(
            0,
            metrics.min_swap_interval,
            metrics.max_swap_interval,
        );
        // SAFETY: `surf` is current on `self.egl.display()`.
        if unsafe { eglSwapInterval(self.egl.display(), swap_interval) } == EGL_FALSE {
            warn!(
                "eglSwapInterval({swap_interval}) failed for {width}x{height} window (err=0x{:x}, metrics={metrics:?})",
                egl_err()
            );
        } else {
            info!(
                "NativeEglPresenter attached ({width}x{height}): swap_interval={swap_interval}, metrics={metrics:?}"
            );
        }
        self.window_surface = surf;
        Ok(())
    }

    fn detach(&mut self) {
        if self.window_surface != EGL_NO_SURFACE {
            let _ = self.make_current(self.egl.pbuffer());
            // SAFETY: Window surface is no longer current; destroying before ANativeWindow release.
            unsafe { eglDestroySurface(self.egl.display(), self.window_surface) };
            self.window_surface = EGL_NO_SURFACE;
        }
        self.clear_image_cache();
        self.clear_offscreen_ring();
    }

    fn present(
        &mut self,
        seq: u64,
        layers: Vec<AslComposeLayer>,
        target: PresentTarget,
        vsync_time_ns: u64,
        _on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        if self.window_surface == EGL_NO_SURFACE
            || target.kms_width <= 0
            || target.kms_height <= 0
            || target.surface_width <= 0
            || target.surface_height <= 0
        {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }
        if let Err(err) = self.make_current(self.window_surface) {
            error!("NativeEglPresenter make_current failed: {err}");
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }
        let (width, height) = (target.surface_width, target.surface_height);
        let layers = apply_viewport_layers(
            layers,
            target.kms_width,
            target.kms_height,
            width,
            height,
            target.viewport,
        );
        // SAFETY: Rendering to default window FBO 0.
        unsafe { glBindFramebuffer(GL_FRAMEBUFFER, 0) };
        let present_fence = self.draw_layers(seq, layers, width, height, false);

        let swap_ok = if let Some(swap_dmg) = self.api.egl_swap_buffers_with_damage_khr {
            let full = [0, 0, width, height];
            // SAFETY: `self.window_surface` is current and `full` is a 4-int damage rect.
            let res =
                unsafe { swap_dmg(self.egl.display(), self.window_surface, full.as_ptr(), 1) };
            res != EGL_FALSE
        } else {
            // SAFETY: `self.window_surface` is current.
            let res = unsafe { eglSwapBuffers(self.egl.display(), self.window_surface) };
            res != EGL_FALSE
        };
        if !swap_ok {
            error!(
                "NativeEglPresenter swap failed (seq={seq}, err=0x{:x})",
                egl_err()
            );
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }

        PresentOutcome::Immediate(FrameResult::Presented {
            seq,
            vsync_time_ns,
            present_fence,
        })
    }

    fn evict_handles(&mut self, handles: &[u32]) {
        if handles.is_empty() {
            return;
        }
        let mut to_destroy = Vec::new();
        for &h in handles {
            if let Some(img) = self.image_cache.remove(&h) {
                to_destroy.push(img);
            }
        }
        if !to_destroy.is_empty() {
            let current = self.make_current(self.egl.pbuffer()).is_ok();
            for img in to_destroy {
                self.destroy_cached_image(&img, current);
            }
        }
    }
}

impl Drop for NativeEglPresenter {
    fn drop(&mut self) {
        self.detach();
        if self.make_current(self.egl.pbuffer()).is_ok() {
            // SAFETY: Deleting shader program while context is current; `self.egl`'s Drop then
            // unbinds and destroys our private pbuffer and context without calling `eglTerminate`.
            unsafe { glDeleteProgram(self.shader.program) };
        }
    }
}

fn compute_layer_ndc(
    layer: &AslComposeLayer,
    (fw, fh): (f32, f32),
    flip_output_y: bool,
) -> (f32, f32, f32, f32) {
    let x0 = 2.0 * (layer.dst_left as f32) / fw - 1.0;
    let x1 = 2.0 * (layer.dst_right as f32) / fw - 1.0;
    let (y0, y1) = if flip_output_y {
        (
            2.0 * (layer.dst_top as f32) / fh - 1.0,
            2.0 * (layer.dst_bottom as f32) / fh - 1.0,
        )
    } else {
        (
            1.0 - 2.0 * (layer.dst_top as f32) / fh,
            1.0 - 2.0 * (layer.dst_bottom as f32) / fh,
        )
    };
    (x0, y0, x1, y1)
}
