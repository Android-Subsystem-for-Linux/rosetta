//! `wlr_render_pass` recording solid-color rects and textured layers for single-pass host GPU
//! composition.

use crate::{
    allocator::RosettaSwapchainBuffer,
    control::{blend_mode, compose_mode},
    proto::{BlendMode, ComposeLayer, ComposeMode},
    renderer::{TextureInfo, inspect_texture, wl_transform_to_hwc},
    sys::{
        ROSETTA_MAX_COMPOSE_LAYERS, ROSETTA_TRANSFORM_NONE, WLR_RENDER_BLEND_MODE_NONE, box_empty,
        container_of, fbox_empty, pixman_region32_rectangles, wl_output_transform, wlr_box,
        wlr_box_intersection, wlr_buffer, wlr_buffer_lock, wlr_fbox, wlr_render_pass,
        wlr_render_pass_impl, wlr_render_pass_init, wlr_render_rect_options,
        wlr_render_rect_options_get_box, wlr_render_texture_options,
        wlr_render_texture_options_get_alpha, wlr_render_texture_options_get_dst_box,
        wlr_render_texture_options_get_src_box,
    },
};
use std::{ffi::c_int, mem, ptr};

#[repr(C)]
struct RosettaRenderPass {
    base: wlr_render_pass,
    target: *mut RosettaSwapchainBuffer,
    layers: Vec<ComposeLayer>,
    retained: Vec<*mut wlr_buffer>,
}

impl RosettaRenderPass {
    fn push_layer(&mut self, layer: ComposeLayer) {
        if self.layers.len() < ROSETTA_MAX_COMPOSE_LAYERS {
            self.layers.push(layer);
        }
    }

    unsafe fn retain_buffer(&mut self, buf: *mut wlr_buffer) {
        if self.retained.contains(&buf) {
            return;
        }
        // SAFETY: `buf` is a valid `wlr_buffer`; balanced by `unlock` in `RosettaSwapchainBuffer`.
        self.retained.push(unsafe { wlr_buffer_lock(buf) });
    }
}

static ROSETTA_PASS_IMPL: wlr_render_pass_impl = wlr_render_pass_impl {
    submit: Some(rosetta_pass_submit),
    add_texture: Some(rosetta_pass_add_texture),
    add_rect: Some(rosetta_pass_add_rect),
};

/// Begins recording a render pass targeting `target`.
///
/// # Safety
/// `target` must be null or a valid `RosettaSwapchainBuffer` outliving the pass.
pub(crate) unsafe fn begin_render_pass(
    target: *mut RosettaSwapchainBuffer,
) -> *mut wlr_render_pass {
    if target.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: zeroed `wlr_render_pass` is initialized immediately by `wlr_render_pass_init`.
    let pass = Box::new(RosettaRenderPass {
        base: unsafe { mem::zeroed() },
        target,
        layers: Vec::with_capacity(16),
        retained: Vec::with_capacity(8),
    });
    let raw = Box::into_raw(pass);
    // SAFETY: `raw` remains pinned until `rosetta_pass_submit` consumes it.
    unsafe {
        wlr_render_pass_init(&raw mut (*raw).base, &raw const ROSETTA_PASS_IMPL);
        &raw mut (*raw).base
    }
}

fn float_to_u8(v: f32) -> u8 {
    if v <= 0.0 {
        0
    } else if v >= 1.0 {
        255
    } else {
        (v * 255.0).round() as u8
    }
}

fn add_rect_box(pass: &mut RosettaRenderPass, b: &wlr_box, rgba: u32, blend: BlendMode) {
    if box_empty(b) {
        return;
    }
    pass.push_layer(ComposeLayer {
        cb_handle: 0,
        compose_mode: compose_mode(ComposeMode::SolidColor),
        dst_left: b.x,
        dst_top: b.y,
        dst_right: b.x + b.width,
        dst_bottom: b.y + b.height,
        src_left: 0.0,
        src_top: 0.0,
        src_right: 1.0,
        src_bottom: 1.0,
        blend_mode: blend_mode(blend),
        alpha: 1.0,
        color_rgba: rgba,
        transform: ROSETTA_TRANSFORM_NONE,
        direct_scanout: false,
    });
}

#[allow(
    clippy::too_many_arguments,
    reason = "computes clipped UV crop directly from source/destination boxes"
)]
fn emit_clipped_texture_layer(
    pass: &mut RosettaRenderPass,
    tex: &TextureInfo,
    src_box: &wlr_fbox,
    dst_box: &wlr_box,
    clipped_dst: &wlr_box,
    alpha: f32,
    blend: BlendMode,
    wl_transform: wl_output_transform,
) {
    let u0 = f64::from(clipped_dst.x - dst_box.x) / f64::from(dst_box.width);
    let u1 = f64::from(clipped_dst.x + clipped_dst.width - dst_box.x) / f64::from(dst_box.width);
    let v0 = f64::from(clipped_dst.y - dst_box.y) / f64::from(dst_box.height);
    let v1 = f64::from(clipped_dst.y + clipped_dst.height - dst_box.y) / f64::from(dst_box.height);

    let sl = (src_box.x + u0 * src_box.width) as f32;
    let sr = (src_box.x + u1 * src_box.width) as f32;
    let st = (src_box.y + v0 * src_box.height) as f32;
    let sb = (src_box.y + v1 * src_box.height) as f32;

    let full_crop = sl <= 0.001
        && st <= 0.001
        && sr >= tex.width as f32 - 0.001
        && sb >= tex.height as f32 - 0.001;

    pass.push_layer(ComposeLayer {
        cb_handle: tex.cb_handle,
        compose_mode: compose_mode(ComposeMode::Device),
        dst_left: clipped_dst.x,
        dst_top: clipped_dst.y,
        dst_right: clipped_dst.x + clipped_dst.width,
        dst_bottom: clipped_dst.y + clipped_dst.height,
        src_left: sl,
        src_top: st,
        src_right: sr,
        src_bottom: sb,
        blend_mode: blend_mode(blend),
        alpha,
        color_rgba: 0,
        transform: wl_transform_to_hwc(wl_transform),
        direct_scanout: full_crop,
    });
}

unsafe extern "C" fn rosetta_pass_add_rect(
    wlr_pass: *mut wlr_render_pass,
    options: *const wlr_render_rect_options,
) {
    // SAFETY: `wlr_pass` and `options` are valid wlroots pointers for this call.
    unsafe {
        let pass = &mut *container_of!(wlr_pass, RosettaRenderPass, base);
        let opts = &*options;
        let mut rect: wlr_box = mem::zeroed();
        wlr_render_rect_options_get_box(options, &raw const (*pass.target).base, &raw mut rect);
        if box_empty(&rect) {
            return;
        }

        let rgba = (u32::from(float_to_u8(opts.color.r)) << 24)
            | (u32::from(float_to_u8(opts.color.g)) << 16)
            | (u32::from(float_to_u8(opts.color.b)) << 8)
            | u32::from(float_to_u8(opts.color.a));
        let blend = if opts.blend_mode == WLR_RENDER_BLEND_MODE_NONE {
            BlendMode::None
        } else {
            BlendMode::Premultiplied
        };

        if opts.clip.is_null() {
            add_rect_box(pass, &rect, rgba, blend);
            return;
        }

        let mut nrects: c_int = 0;
        let rects = pixman_region32_rectangles(opts.clip.cast_mut(), &raw mut nrects);
        for i in 0..nrects.max(0) as usize {
            let r = &*rects.add(i);
            let clip = wlr_box {
                x: r.x1,
                y: r.y1,
                width: r.x2 - r.x1,
                height: r.y2 - r.y1,
            };
            let mut inter: wlr_box = mem::zeroed();
            if wlr_box_intersection(&raw mut inter, &raw const rect, &raw const clip) {
                add_rect_box(pass, &inter, rgba, blend);
            }
        }
    }
}

unsafe extern "C" fn rosetta_pass_add_texture(
    wlr_pass: *mut wlr_render_pass,
    options: *const wlr_render_texture_options,
) {
    // SAFETY: `wlr_pass` and `options` are valid wlroots pointers for this call.
    unsafe {
        let pass = &mut *container_of!(wlr_pass, RosettaRenderPass, base);
        let opts = &*options;
        let Some(tex) = inspect_texture(opts.texture) else {
            return;
        };
        if tex.cb_handle == 0 {
            return;
        }

        let mut src_box: wlr_fbox = mem::zeroed();
        let mut dst_box: wlr_box = mem::zeroed();
        wlr_render_texture_options_get_src_box(options, &raw mut src_box);
        wlr_render_texture_options_get_dst_box(options, &raw mut dst_box);
        if box_empty(&dst_box) || fbox_empty(&src_box) {
            return;
        }

        if !tex.gfx_buf.is_null() {
            pass.retain_buffer(&raw mut (*tex.gfx_buf).base);
        }

        let alpha = wlr_render_texture_options_get_alpha(options);
        let blend = if opts.blend_mode == WLR_RENDER_BLEND_MODE_NONE {
            BlendMode::None
        } else {
            BlendMode::Premultiplied
        };

        if opts.clip.is_null() {
            emit_clipped_texture_layer(
                pass,
                &tex,
                &src_box,
                &dst_box,
                &dst_box,
                alpha,
                blend,
                opts.transform,
            );
            return;
        }

        let mut nrects: c_int = 0;
        let rects = pixman_region32_rectangles(opts.clip.cast_mut(), &raw mut nrects);
        for i in 0..nrects.max(0) as usize {
            let r = &*rects.add(i);
            let clip = wlr_box {
                x: r.x1,
                y: r.y1,
                width: r.x2 - r.x1,
                height: r.y2 - r.y1,
            };
            let mut inter: wlr_box = mem::zeroed();
            if wlr_box_intersection(&raw mut inter, &raw const dst_box, &raw const clip) {
                emit_clipped_texture_layer(
                    pass,
                    &tex,
                    &src_box,
                    &dst_box,
                    &inter,
                    alpha,
                    blend,
                    opts.transform,
                );
            }
        }
    }
}

unsafe extern "C" fn rosetta_pass_submit(wlr_pass: *mut wlr_render_pass) -> bool {
    // SAFETY: `wlr_pass` is consumed on submit; transfer layers and retained buffers to `target`.
    unsafe {
        let pass = Box::from_raw(container_of!(wlr_pass, RosettaRenderPass, base));
        let target = &mut *pass.target;
        target.clear();
        target.layers = pass.layers;
        target.retained = pass.retained;
        true
    }
}
