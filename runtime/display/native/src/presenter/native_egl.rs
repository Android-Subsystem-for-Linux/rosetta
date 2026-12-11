//! Tier 2 single-pass native EGL / GLES 3.2 hardware presenter (Tier 1 >8-layer /
//! non-SurfaceFlinger offscreen AHB fallback composer and `debug.rosetta.presenter=egl` override).

use std::collections::HashMap;
use std::ffi::{c_int, c_uint, c_void};
use std::os::fd::OwnedFd;
use std::ptr::NonNull;
use std::sync::Arc;

use log::{error, warn};

use crate::bridge::{
    ADATASPACE_SRGB, FrameResult, ROSETTA_BLEND_NONE, ROSETTA_COMPOSE_DEVICE,
    ROSETTA_COMPOSE_SOLID_COLOR, RosettaComposeLayer,
};
use crate::pixel::is_opaque_fourcc;

use super::ahb_2d::{Native2dStore, OwnedAhb, acquire_layer_ahb};
use super::egl_api::*;
use super::egl_shader::{
    OffscreenRing, ShaderProgram, choose_egl_config, compile_program, create_draw_done_fence,
    create_egl_context, create_egl_image_for_ahb, egl_err, has_egl_extension,
    wait_acquire_fence_on_gpu,
};
use super::{FramePresenter, FrameResultFn, PresentOutcome, PresenterTier, layer_quad_uvs};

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
    display: EglDisplay,
    config: EglConfig,
    context: EglContext,
    pbuffer: EglSurface,
    window_surface: EglSurface,
    width: i32,
    height: i32,
    shader: ShaderProgram,
    has_native_fence: bool,
    image_cache: HashMap<u32, CachedImage>,
    last_read_fences: HashMap<u32, Arc<OwnedFd>>,
    displayed_cbs: Vec<u32>,
    offscreen: OffscreenRing,
}

impl NativeEglPresenter {
    pub fn new(ahb_2d: Arc<Native2dStore>) -> Result<Self, String> {
        let api = EglApi::load()?;
        // SAFETY: Querying Android's default EGL display; never terminated during process lifetime.
        let display = unsafe { (api.egl_get_display)(EGL_DEFAULT_DISPLAY) };
        if display == EGL_NO_DISPLAY {
            return Err("eglGetDisplay(EGL_DEFAULT_DISPLAY) failed".into());
        }
        let mut major: EglInt = 0;
        let mut minor: EglInt = 0;
        // SAFETY: `display` is valid and `major`/`minor` are stack outputs.
        if unsafe { (api.egl_initialize)(display, &mut major, &mut minor) } == EGL_FALSE {
            return Err(format!("eglInitialize failed (err=0x{:x})", egl_err(api)));
        }

        let config = choose_egl_config(api, display)?;
        let context = create_egl_context(api, display, config)?;

        let pbuf_attrs = [EGL_WIDTH, 1, EGL_HEIGHT, 1, EGL_NONE];
        // SAFETY: Creating a 1x1 pbuffer so GL resources can be created and destroyed off-window.
        let pbuffer =
            unsafe { (api.egl_create_pbuffer_surface)(display, config, pbuf_attrs.as_ptr()) };
        if pbuffer == EGL_NO_SURFACE {
            // SAFETY: Cleaning up freshly created context on failure.
            unsafe { (api.egl_destroy_context)(display, context) };
            return Err(format!(
                "eglCreatePbufferSurface failed (err=0x{:x})",
                egl_err(api)
            ));
        }

        // SAFETY: Making our thread-private context current on `pbuffer` for shader compilation.
        if unsafe { (api.egl_make_current)(display, pbuffer, pbuffer, context) } == EGL_FALSE {
            // SAFETY: Cleaning up on init failure.
            unsafe {
                (api.egl_destroy_surface)(display, pbuffer);
                (api.egl_destroy_context)(display, context);
            }
            return Err(format!(
                "eglMakeCurrent(pbuffer) failed (err=0x{:x})",
                egl_err(api)
            ));
        }

        let shader = match compile_program(api) {
            Ok(s) => s,
            Err(err) => {
                // SAFETY: Releasing context and pbuffer on shader compile error.
                unsafe {
                    (api.egl_make_current)(display, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
                    (api.egl_destroy_surface)(display, pbuffer);
                    (api.egl_destroy_context)(display, context);
                }
                return Err(err);
            }
        };

        let has_native_fence = has_egl_extension(api, display, "EGL_ANDROID_native_fence_sync")
            && api.egl_create_sync_khr.is_some()
            && api.egl_destroy_sync_khr.is_some()
            && api.egl_wait_sync_khr.is_some()
            && api.egl_dup_native_fence_fd.is_some();

        Ok(Self {
            api,
            ahb_2d,
            display,
            config,
            context,
            pbuffer,
            window_surface: EGL_NO_SURFACE,
            width: 0,
            height: 0,
            shader,
            has_native_fence,
            image_cache: HashMap::new(),
            last_read_fences: HashMap::new(),
            displayed_cbs: Vec::new(),
            offscreen: OffscreenRing::default(),
        })
    }

    fn make_current(&self, surface: EglSurface) -> Result<(), String> {
        let target = if surface != EGL_NO_SURFACE {
            surface
        } else {
            self.pbuffer
        };
        // SAFETY: `self.context` and `target` belong to `self.display` on the VSYNC thread.
        if unsafe { (self.api.egl_make_current)(self.display, target, target, self.context) }
            == EGL_FALSE
        {
            return Err(format!(
                "eglMakeCurrent failed (err=0x{:x})",
                egl_err(self.api)
            ));
        }
        Ok(())
    }

    fn destroy_cached_image(&self, img: &CachedImage) {
        // SAFETY: Context is current; destroying GL texture and EGLImage owned by cache entry.
        unsafe {
            (self.api.gl_delete_textures)(1, &img.gl_tex);
            (self.api.egl_destroy_image_khr)(self.display, img.egl_image);
        }
    }

    fn clear_image_cache(&mut self) {
        if self.make_current(self.pbuffer).is_ok() {
            let entries: Vec<CachedImage> = self.image_cache.drain().map(|(_, v)| v).collect();
            for img in entries {
                self.destroy_cached_image(&img);
            }
        } else {
            self.image_cache.clear();
        }
    }

    fn clear_offscreen_ring(&mut self) {
        let current = self.make_current(self.pbuffer).is_ok();
        self.offscreen.clear(self.api, self.display, current);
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
            self.destroy_cached_image(&stale);
        }

        if self.image_cache.len() >= MAX_IMAGE_CACHE
            && let Some(oldest_key) = self
                .image_cache
                .iter()
                .min_by_key(|(_, v)| v.last_seq)
                .map(|(&k, _)| k)
            && let Some(evicted) = self.image_cache.remove(&oldest_key)
        {
            self.destroy_cached_image(&evicted);
        }

        let desc = ahb.describe();
        let egl_image = match create_egl_image_for_ahb(self.api, self.display, ahb) {
            Ok(img) => img,
            Err(err) => {
                warn!("EGLImage import failed for cb={cb_handle}: {err}");
                return None;
            }
        };

        let mut gl_tex: c_uint = 0;
        // SAFETY: Context is current; binding external AHB EGLImage to GL_TEXTURE_EXTERNAL_OES.
        unsafe {
            (self.api.gl_gen_textures)(1, &mut gl_tex);
            (self.api.gl_bind_texture)(GL_TEXTURE_EXTERNAL_OES, gl_tex);
            (self.api.gl_tex_parameteri)(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MIN_FILTER, GL_LINEAR);
            (self.api.gl_tex_parameteri)(GL_TEXTURE_EXTERNAL_OES, GL_TEXTURE_MAG_FILTER, GL_LINEAR);
            (self.api.gl_tex_parameteri)(
                GL_TEXTURE_EXTERNAL_OES,
                GL_TEXTURE_WRAP_S,
                GL_CLAMP_TO_EDGE,
            );
            (self.api.gl_tex_parameteri)(
                GL_TEXTURE_EXTERNAL_OES,
                GL_TEXTURE_WRAP_T,
                GL_CLAMP_TO_EDGE,
            );
            (self.api.gl_egl_image_target_texture_2d_oes)(GL_TEXTURE_EXTERNAL_OES, egl_image);
            (self.api.gl_bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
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
        layer: &RosettaComposeLayer,
        ahb: Option<&OwnedAhb>,
        used_cbs: &mut Vec<u32>,
    ) -> Option<[(f32, f32); 4]> {
        match layer.compose_mode {
            ROSETTA_COMPOSE_DEVICE => {
                let ahb = ahb?;
                let (gl_tex, buf_w, buf_h) =
                    self.get_or_import_texture(layer.cb_handle, ahb, seq)?;
                used_cbs.push(layer.cb_handle);
                let bw = buf_w as f32;
                let bh = buf_h as f32;
                let u0 = (layer.src_left / bw).clamp(0.0, 1.0);
                let v0 = (layer.src_top / bh).clamp(0.0, 1.0);
                let u1 = (layer.src_right / bw).clamp(0.0, 1.0);
                let v1 = (layer.src_bottom / bh).clamp(0.0, 1.0);
                let force_opaque = i32::from(
                    layer.blend_mode == ROSETTA_BLEND_NONE || is_opaque_fourcc(layer.drm_fourcc),
                );
                let swizzle_rb = i32::from(self.ahb_2d.needs_rb_swizzle(layer.cb_handle));
                // SAFETY: Binding layer external texture and uniforms on current context.
                unsafe {
                    (self.api.gl_active_texture)(GL_TEXTURE0);
                    (self.api.gl_bind_texture)(GL_TEXTURE_EXTERNAL_OES, gl_tex);
                    (self.api.gl_uniform1i)(self.shader.u_mode, 0);
                    (self.api.gl_uniform1i)(self.shader.u_force_opaque, force_opaque);
                    (self.api.gl_uniform1i)(self.shader.u_swizzle_rb, swizzle_rb);
                }
                Some(layer_quad_uvs(u0, v0, u1, v1, layer.transform))
            }
            ROSETTA_COMPOSE_SOLID_COLOR => {
                // SAFETY: Setting solid color uniforms on current context.
                unsafe {
                    (self.api.gl_uniform1i)(self.shader.u_mode, 1);
                    (self.api.gl_uniform4f)(
                        self.shader.u_color,
                        f32::from(layer.color_r) / 255.0,
                        f32::from(layer.color_g) / 255.0,
                        f32::from(layer.color_b) / 255.0,
                        f32::from(layer.color_a) / 255.0,
                    );
                }
                Some([(0.0, 0.0); 4])
            }
            _ => None,
        }
    }

    fn draw_layers(
        &mut self,
        seq: u64,
        layers: Vec<RosettaComposeLayer>,
        fb_w: i32,
        fb_h: i32,
        flip_output_y: bool,
    ) -> (Option<OwnedFd>, Vec<u32>) {
        let mut used_cbs = Vec::with_capacity(layers.len());
        // SAFETY: Context and target framebuffer are bound on the VSYNC thread.
        unsafe {
            (self.api.gl_viewport)(0, 0, fb_w, fb_h);
            (self.api.gl_clear_color)(0.0, 0.0, 0.0, 1.0);
            (self.api.gl_clear)(GL_COLOR_BUFFER_BIT);
            (self.api.gl_use_program)(self.shader.program);
            (self.api.gl_uniform1i)(self.shader.u_tex, 0);
            (self.api.gl_enable_vertex_attrib_array)(self.shader.a_pos);
            (self.api.gl_enable_vertex_attrib_array)(self.shader.a_tex);
        }

        let fw = fb_w as f32;
        let fh = fb_h as f32;
        for mut layer in layers {
            if layer.dst_right <= layer.dst_left || layer.dst_bottom <= layer.dst_top {
                continue;
            }
            let acquired_ahb = if layer.compose_mode == ROSETTA_COMPOSE_DEVICE {
                let Some(acquired) = acquire_layer_ahb(&self.ahb_2d, layer.cb_handle) else {
                    continue;
                };
                if layer.acquire_fence.is_none() {
                    layer.acquire_fence = acquired.default_acquire_fence;
                }
                if let Some(video_ds) = acquired.default_dataspace
                    && (layer.dataspace == 0 || layer.dataspace == ADATASPACE_SRGB)
                {
                    // Align dataspace resolution with Tier 1; GLES `samplerExternalOES`
                    // uses the AHB's gralloc dataspace metadata when sampling into sRGB.
                    layer.dataspace = video_ds;
                }
                Some(acquired.ahb)
            } else {
                None
            };
            if let Some(fence) = layer.acquire_fence.take() {
                wait_acquire_fence_on_gpu(self.api, self.display, self.has_native_fence, fence);
            }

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

            let blend = layer.blend_mode != ROSETTA_BLEND_NONE || layer.alpha < 1.0;
            // SAFETY: Setting GL blend state for this layer.
            unsafe {
                if blend {
                    (self.api.gl_enable)(GL_BLEND);
                    (self.api.gl_blend_func)(GL_ONE, GL_ONE_MINUS_SRC_ALPHA);
                } else {
                    (self.api.gl_disable)(GL_BLEND);
                }
                (self.api.gl_uniform1f)(self.shader.u_alpha, layer.alpha.clamp(0.0, 1.0));
            }

            let Some(uvs) =
                self.bind_layer_source(seq, &layer, acquired_ahb.as_ref(), &mut used_cbs)
            else {
                continue;
            };

            let verts: [f32; 16] = [
                x0, y0, uvs[0].0, uvs[0].1, x1, y0, uvs[1].0, uvs[1].1, x0, y1, uvs[2].0, uvs[2].1,
                x1, y1, uvs[3].0, uvs[3].1,
            ];
            let stride = (4 * std::mem::size_of::<f32>()) as c_int;
            // SAFETY: `verts` stays live across `glDrawArrays`; offsets 0 and 2 floats are in bounds.
            unsafe {
                (self.api.gl_vertex_attrib_pointer)(
                    self.shader.a_pos,
                    2,
                    GL_FLOAT,
                    0,
                    stride,
                    verts.as_ptr().cast(),
                );
                (self.api.gl_vertex_attrib_pointer)(
                    self.shader.a_tex,
                    2,
                    GL_FLOAT,
                    0,
                    stride,
                    verts.as_ptr().add(2).cast(),
                );
                (self.api.gl_draw_arrays)(GL_TRIANGLE_STRIP, 0, 4);
            }
        }

        // SAFETY: Restoring clean vertex attrib and texture state before creating release fence.
        unsafe {
            (self.api.gl_disable_vertex_attrib_array)(self.shader.a_pos);
            (self.api.gl_disable_vertex_attrib_array)(self.shader.a_tex);
            (self.api.gl_bind_texture)(GL_TEXTURE_EXTERNAL_OES, 0);
            (self.api.gl_use_program)(0);
        }

        let fence = create_draw_done_fence(self.api, self.display, self.has_native_fence);
        (fence, used_cbs)
    }

    fn collect_replaced_fences(
        &mut self,
        used_cbs: &[u32],
        draw_fence: Option<OwnedFd>,
    ) -> HashMap<u32, OwnedFd> {
        let mut release_fences = HashMap::new();
        for prev_cb in std::mem::take(&mut self.displayed_cbs) {
            if !used_cbs.contains(&prev_cb)
                && let Some(prev_fence) = self.last_read_fences.remove(&prev_cb)
                && let Ok(dup) = prev_fence.try_clone()
            {
                release_fences.insert(prev_cb, dup);
            }
        }
        if let Some(fence) = draw_fence {
            let shared = Arc::new(fence);
            for &cb in used_cbs {
                self.last_read_fences.insert(cb, Arc::clone(&shared));
            }
        } else {
            for &cb in used_cbs {
                self.last_read_fences.remove(&cb);
            }
        }
        self.displayed_cbs = used_cbs.to_vec();
        release_fences
    }

    /// Composes `layers` in a single GLES pass into a ring-buffered scanout `AHardwareBuffer`.
    /// Used by `SurfaceControlPresenter` when the scene exceeds hardware overlay limits.
    pub fn compose_to_ahb(
        &mut self,
        seq: u64,
        layers: Vec<RosettaComposeLayer>,
        width: i32,
        height: i32,
    ) -> Result<ComposedAhbFrame, String> {
        self.make_current(self.pbuffer)?;
        let (fbo, out_ahb) = self
            .offscreen
            .acquire_next(self.api, self.display, width, height)?;

        // SAFETY: Binding our offscreen FBO on current context.
        unsafe { (self.api.gl_bind_framebuffer)(GL_FRAMEBUFFER, fbo) };
        let (draw_fence, used_cbs) = self.draw_layers(seq, layers, width, height, true);
        // SAFETY: Unbinding offscreen FBO.
        unsafe { (self.api.gl_bind_framebuffer)(GL_FRAMEBUFFER, 0) };

        let acquire_fence = draw_fence.as_ref().and_then(|f| f.try_clone().ok());
        let release_fences = self.collect_replaced_fences(&used_cbs, draw_fence);
        Ok(ComposedAhbFrame {
            ahb: out_ahb,
            acquire_fence,
            release_fences,
        })
    }
}

pub struct ComposedAhbFrame {
    pub ahb: OwnedAhb,
    pub acquire_fence: Option<OwnedFd>,
    pub release_fences: HashMap<u32, OwnedFd>,
}

impl FramePresenter for NativeEglPresenter {
    fn tier(&self) -> PresenterTier {
        PresenterTier::NativeEgl
    }

    fn attach(&mut self, window: NonNull<c_void>, width: i32, height: i32) -> Result<(), String> {
        self.detach();
        let attrs = [EGL_NONE];
        // SAFETY: `window` is a live `ANativeWindow*` kept alive by `VsyncPresenter` until `detach()`.
        let surf = unsafe {
            (self.api.egl_create_window_surface)(
                self.display,
                self.config,
                window.as_ptr(),
                attrs.as_ptr(),
            )
        };
        if surf == EGL_NO_SURFACE {
            return Err(format!(
                "eglCreateWindowSurface({width}x{height}) failed (err=0x{:x})",
                egl_err(self.api)
            ));
        }
        if let Err(err) = self.make_current(surf) {
            // SAFETY: Destroying freshly created surface on failure.
            unsafe { (self.api.egl_destroy_surface)(self.display, surf) };
            return Err(err);
        }
        // AChoreographer already paces frames to VSYNC; avoid redundant swap blocking.
        // SAFETY: `surf` is current on `self.display`.
        unsafe { (self.api.egl_swap_interval)(self.display, 0) };
        self.window_surface = surf;
        self.width = width;
        self.height = height;
        Ok(())
    }

    fn detach(&mut self) {
        if self.window_surface != EGL_NO_SURFACE {
            let _ = self.make_current(self.pbuffer);
            // SAFETY: Window surface is no longer current; destroying before ANativeWindow release.
            unsafe { (self.api.egl_destroy_surface)(self.display, self.window_surface) };
            self.window_surface = EGL_NO_SURFACE;
        }
        self.width = 0;
        self.height = 0;
        self.displayed_cbs.clear();
        self.last_read_fences.clear();
        self.clear_image_cache();
        self.clear_offscreen_ring();
    }

    fn present(
        &mut self,
        seq: u64,
        layers: Vec<RosettaComposeLayer>,
        width: i32,
        height: i32,
        vsync_time_ns: u64,
        _on_frame_result: &FrameResultFn,
    ) -> PresentOutcome {
        if self.window_surface == EGL_NO_SURFACE || width <= 0 || height <= 0 {
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }
        if let Err(err) = self.make_current(self.window_surface) {
            error!("NativeEglPresenter make_current failed: {err}");
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }
        // SAFETY: Rendering to default window FBO 0.
        unsafe { (self.api.gl_bind_framebuffer)(GL_FRAMEBUFFER, 0) };
        let (draw_fence, used_cbs) = self.draw_layers(seq, layers, width, height, false);

        let swap_ok = if let Some(swap_dmg) = self.api.egl_swap_buffers_with_damage_khr {
            let full = [0, 0, width, height];
            // SAFETY: `self.window_surface` is current and `full` is a 4-int damage rect.
            let res = unsafe { swap_dmg(self.display, self.window_surface, full.as_ptr(), 1) };
            res != EGL_FALSE
        } else {
            // SAFETY: `self.window_surface` is current.
            let res = unsafe { (self.api.egl_swap_buffers)(self.display, self.window_surface) };
            res != EGL_FALSE
        };
        if !swap_ok {
            error!(
                "NativeEglPresenter swap failed (seq={seq}, err=0x{:x})",
                egl_err(self.api)
            );
            return PresentOutcome::Immediate(FrameResult::Discarded { seq });
        }

        let release_fences = self.collect_replaced_fences(&used_cbs, draw_fence);
        PresentOutcome::Immediate(FrameResult::Presented {
            seq,
            vsync_time_ns,
            release_fences,
        })
    }

    fn evict_handles(&mut self, handles: &[u32]) {
        if handles.is_empty() {
            return;
        }
        let mut to_destroy = Vec::new();
        for &h in handles {
            self.last_read_fences.remove(&h);
            if let Some(img) = self.image_cache.remove(&h) {
                to_destroy.push(img);
            }
        }
        if !to_destroy.is_empty() && self.make_current(self.pbuffer).is_ok() {
            for img in to_destroy {
                self.destroy_cached_image(&img);
            }
        }
    }
}

impl Drop for NativeEglPresenter {
    fn drop(&mut self) {
        self.detach();
        if self.make_current(self.pbuffer).is_ok() {
            // SAFETY: Deleting shader program while context is current.
            unsafe { (self.api.gl_delete_program)(self.shader.program) };
        }
        // SAFETY: Unbinding and destroying our private context and pbuffer (never eglTerminate!).
        unsafe {
            (self.api.egl_make_current)(
                self.display,
                EGL_NO_SURFACE,
                EGL_NO_SURFACE,
                EGL_NO_CONTEXT,
            );
            (self.api.egl_destroy_surface)(self.display, self.pbuffer);
            (self.api.egl_destroy_context)(self.display, self.context);
        }
    }
}
