/* Picture submission, V4L2 sync, and zero-copy DRM PRIME 2 surface export. */
#include "bitstream.h"
#include "codec_pack.h"
#include "va_internal.h"

#include <linux/videodev2.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>
#include <va/va_drmcommon.h>

#ifndef DRM_FORMAT_R8
#define DRM_FORMAT_R8 0x20203852u
#endif
#ifndef DRM_FORMAT_GR88
#define DRM_FORMAT_GR88 0x38385247u
#endif
#ifndef DRM_FORMAT_R16
#define DRM_FORMAT_R16 0x20363152u
#endif
#ifndef DRM_FORMAT_GR1616
#define DRM_FORMAT_GR1616 0x32335247u
#endif
#ifndef DRM_FORMAT_NV12
#define DRM_FORMAT_NV12 0x3231564eu
#endif
#ifndef DRM_FORMAT_P010
#define DRM_FORMAT_P010 0x30313050u
#endif
#ifndef V4L2_PIX_FMT_P010
#define V4L2_PIX_FMT_P010 v4l2_fourcc('P', '0', '1', '0')
#endif

static bool bind_dequeued_frame(asl_driver *d, asl_context *c, const asl_v4l2_frame *f) {
    for (int i = 0; i < MAX_SURFACES; i++) {
        asl_surface *s = &d->surfaces[i];
        if (s->used && s->owner_ctx == c->id && s->state == SURF_DECODING && s->pending_pts == f->pts_us) {
            asl_release_surface_capture(d, s);
            s->frame = *f;
            s->has_cap = true;
            s->state = SURF_READY;
            return true;
        }
    }
    VASurfaceID sid = (VASurfaceID)(f->pts_us & 0xffffff);
    asl_surface *s = asl_find_surface(d, sid);
    if (s && s->owner_ctx == c->id) {
        asl_release_surface_capture(d, s);
        s->frame = *f;
        s->has_cap = true;
        s->state = SURF_READY;
        return true;
    }
    (void)asl_v4l2_requeue_capture(&c->dec, f->cap_index);
    return false;
}

static void poll_ready_captures(asl_driver *d, asl_context *c, int timeout_ms) {
    asl_v4l2_frame f;
    while (asl_v4l2_dequeue_frame(&c->dec, &f, timeout_ms) == 1) {
        bind_dequeued_frame(d, c, &f);
        timeout_ms = 0;
    }
}

static uint8_t *ensure_staging(asl_context *c, size_t need) {
    if (c->staging_cap >= need) {
        return c->staging;
    }
    size_t cap = c->staging_cap ? c->staging_cap : 262144;
    while (cap < need) {
        cap *= 2;
    }
    uint8_t *p = (uint8_t *)realloc(c->staging, cap);
    if (!p) {
        return NULL;
    }
    c->staging = p;
    c->staging_cap = cap;
    return p;
}

static bool append_bytes(asl_context *c, size_t *pos, const uint8_t *src, size_t len) {
    if (!ensure_staging(c, *pos + len)) {
        return false;
    }
    memcpy(c->staging + *pos, src, len);
    *pos += len;
    return true;
}

static bool append_annexb_slice(asl_context *c, size_t *pos, const uint8_t *src, size_t len) {
    static const uint8_t kSC[4] = {0, 0, 0, 1};
    if (asl_skip_start_code(src, len) == 0) {
        if (!append_bytes(c, pos, kSC, 4)) {
            return false;
        }
    }
    return append_bytes(c, pos, src, len);
}

static VAStatus pack_h264_frame(asl_driver *d, asl_context *c, size_t *out_len, bool *out_key) {
    const VAPictureParameterBufferH264 *pic = NULL;
    const VAIQMatrixBufferH264 *iq = NULL;
    const VASliceParameterBufferH264 *first_sp = NULL;
    const uint8_t *first_slice = NULL;
    size_t first_len = 0;

    for (uint32_t i = 0; i < c->num_pic_bufs; i++) {
        asl_buffer *b = asl_find_buffer(d, c->pic_bufs[i]);
        if (!b) {
            continue;
        }
        if (b->type == VAPictureParameterBufferType && b->elem_size >= sizeof(*pic)) {
            pic = (const VAPictureParameterBufferH264 *)b->data;
        } else if (b->type == VAIQMatrixBufferType && b->elem_size >= sizeof(*iq)) {
            iq = (const VAIQMatrixBufferH264 *)b->data;
        } else if (b->type == VASliceParameterBufferType && !first_sp && b->elem_size >= sizeof(*first_sp)) {
            first_sp = (const VASliceParameterBufferH264 *)b->data;
        } else if (b->type == VASliceDataBufferType && !first_slice) {
            first_slice = b->data;
            first_len = (size_t)b->elem_size * b->num_elements;
        }
    }
    if (!pic || !first_slice || first_len == 0) {
        return VA_STATUS_ERROR_INVALID_BUFFER;
    }

    const uint8_t *probe = first_slice;
    size_t probe_len = first_len;
    if (first_sp && first_sp->slice_data_offset < first_len) {
        probe = first_slice + first_sp->slice_data_offset;
        probe_len = first_len - first_sp->slice_data_offset;
        if (first_sp->slice_data_size > 0 && first_sp->slice_data_size < probe_len) {
            probe_len = first_sp->slice_data_size;
        }
    }
    uint8_t nal_type = 0;
    uint32_t pps_id = asl_h264_parse_slice_pps_id(probe, probe_len, &nal_type);
    *out_key = (nal_type == 5);

    if (first_sp) {
        uint8_t stype = first_sp->slice_type % 5u;
        if (stype == 0u || stype == 3u) {
            c->last_def_l0 = first_sp->num_ref_idx_l0_active_minus1;
        } else if (stype == 1u) {
            c->last_def_l0 = first_sp->num_ref_idx_l0_active_minus1;
            c->last_def_l1 = first_sp->num_ref_idx_l1_active_minus1;
        }
    }
    uint8_t sps[512];
    uint8_t pps[512];
    size_t sps_len = asl_h264_build_sps(sps, sizeof(sps), c->profile, pic, c->width, c->height);
    if (sps_len == 0) {
        return VA_STATUS_ERROR_OPERATION_FAILED;
    }
    size_t pps_len = asl_h264_build_pps(
        pps, sizeof(pps), c->profile, pic, iq, pps_id, c->last_def_l0, c->last_def_l1);
    if (pps_len == 0) {
        return VA_STATUS_ERROR_OPERATION_FAILED;
    }

    size_t pos = 0;
    bool sps_changed = (sps_len != c->last_sps_len) || memcmp(sps, c->last_sps, sps_len) != 0;
    bool pps_changed = (pps_len != c->last_pps_len) || memcmp(pps, c->last_pps, pps_len) != 0;
    bool emit_sps = sps_changed || *out_key;
    if (emit_sps) {
        if (!append_bytes(c, &pos, sps, sps_len)) {
            return VA_STATUS_ERROR_ALLOCATION_FAILED;
        }
        memcpy(c->last_sps, sps, sps_len);
        c->last_sps_len = sps_len;
    }
    if (emit_sps || pps_changed) {
        if (!append_bytes(c, &pos, pps, pps_len)) {
            return VA_STATUS_ERROR_ALLOCATION_FAILED;
        }
        memcpy(c->last_pps, pps, pps_len);
        c->last_pps_len = pps_len;
    }

    const asl_buffer *pending_sp = NULL;
    for (uint32_t i = 0; i < c->num_pic_bufs; i++) {
        asl_buffer *b = asl_find_buffer(d, c->pic_bufs[i]);
        if (!b) {
            continue;
        }
        if (b->type == VASliceParameterBufferType) {
            pending_sp = b;
        } else if (b->type == VASliceDataBufferType) {
            size_t total = (size_t)b->elem_size * b->num_elements;
            if (pending_sp && pending_sp->elem_size >= sizeof(VASliceParameterBufferH264)) {
                const VASliceParameterBufferH264 *sps =
                    (const VASliceParameterBufferH264 *)pending_sp->data;
                for (uint32_t j = 0; j < pending_sp->num_elements; j++) {
                    if (sps[j].slice_data_offset + sps[j].slice_data_size <= total &&
                        sps[j].slice_data_size > 0) {
                        if (!append_annexb_slice(
                                c, &pos, b->data + sps[j].slice_data_offset, sps[j].slice_data_size)) {
                            return VA_STATUS_ERROR_ALLOCATION_FAILED;
                        }
                    }
                }
                pending_sp = NULL;
            } else if (total > 0 && !append_annexb_slice(c, &pos, b->data, total)) {
                return VA_STATUS_ERROR_ALLOCATION_FAILED;
            }
        }
    }
    *out_len = pos;
    return pos > 0 ? VA_STATUS_SUCCESS : VA_STATUS_ERROR_INVALID_BUFFER;
}

static VAStatus pack_hevc_frame(asl_driver *d, asl_context *c, size_t *out_len, bool *out_key) {
    const VAPictureParameterBufferHEVC *pic = NULL;
    const VASliceParameterBufferHEVC *first_sp = NULL;
    const uint8_t *first_slice = NULL;
    size_t first_len = 0;

    for (uint32_t i = 0; i < c->num_pic_bufs; i++) {
        asl_buffer *b = asl_find_buffer(d, c->pic_bufs[i]);
        if (!b) {
            continue;
        }
        if (b->type == VAPictureParameterBufferType && b->elem_size >= sizeof(*pic)) {
            pic = (const VAPictureParameterBufferHEVC *)b->data;
        } else if (b->type == VASliceParameterBufferType && !first_sp && b->elem_size >= sizeof(*first_sp)) {
            first_sp = (const VASliceParameterBufferHEVC *)b->data;
        } else if (b->type == VASliceDataBufferType && !first_slice) {
            first_slice = b->data;
            first_len = (size_t)b->elem_size * b->num_elements;
        }
    }
    if (!pic || !first_slice || first_len == 0) {
        return VA_STATUS_ERROR_INVALID_BUFFER;
    }

    const uint8_t *probe = first_slice;
    size_t probe_len = first_len;
    if (first_sp && first_sp->slice_data_offset < first_len) {
        probe = first_slice + first_sp->slice_data_offset;
        probe_len = first_len - first_sp->slice_data_offset;
        if (first_sp->slice_data_size > 0 && first_sp->slice_data_size < probe_len) {
            probe_len = first_sp->slice_data_size;
        }
    }
    uint8_t nut = 0;
    uint32_t pps_id = asl_hevc_parse_slice_pps_id(probe, probe_len, &nut);
    *out_key = (nut >= 16 && nut <= 21);

    uint8_t vps[256];
    uint8_t sps[512];
    uint8_t pps[512];
    size_t vps_len = asl_hevc_build_vps(vps, sizeof(vps), c->profile, pic);
    size_t sps_len = vps_len
        ? asl_hevc_build_sps(sps, sizeof(sps), c->profile, pic, c->width, c->height)
        : 0;
    size_t pps_len = (vps_len && sps_len)
        ? asl_hevc_build_pps(pps, sizeof(pps), pic, pps_id)
        : 0;
    if (!vps_len || !sps_len || !pps_len) {
        return VA_STATUS_ERROR_OPERATION_FAILED;
    }

    size_t pos = 0;
    bool vps_changed = (vps_len != c->last_vps_len) || memcmp(vps, c->last_vps, vps_len) != 0;
    bool sps_changed = (sps_len != c->last_sps_len) || memcmp(sps, c->last_sps, sps_len) != 0;
    bool pps_changed = (pps_len != c->last_pps_len) || memcmp(pps, c->last_pps, pps_len) != 0;
    bool emit_vsps = vps_changed || sps_changed || *out_key;
    if (emit_vsps) {
        if (!append_bytes(c, &pos, vps, vps_len) || !append_bytes(c, &pos, sps, sps_len)) {
            return VA_STATUS_ERROR_ALLOCATION_FAILED;
        }
        memcpy(c->last_vps, vps, vps_len);
        c->last_vps_len = vps_len;
        memcpy(c->last_sps, sps, sps_len);
        c->last_sps_len = sps_len;
    }
    if (emit_vsps || pps_changed) {
        if (!append_bytes(c, &pos, pps, pps_len)) {
            return VA_STATUS_ERROR_ALLOCATION_FAILED;
        }
        memcpy(c->last_pps, pps, pps_len);
        c->last_pps_len = pps_len;
    }

    const asl_buffer *pending_sp = NULL;
    for (uint32_t i = 0; i < c->num_pic_bufs; i++) {
        asl_buffer *b = asl_find_buffer(d, c->pic_bufs[i]);
        if (!b) {
            continue;
        }
        if (b->type == VASliceParameterBufferType) {
            pending_sp = b;
        } else if (b->type == VASliceDataBufferType) {
            size_t total = (size_t)b->elem_size * b->num_elements;
            if (pending_sp && pending_sp->elem_size >= sizeof(VASliceParameterBufferHEVC)) {
                const VASliceParameterBufferHEVC *sps =
                    (const VASliceParameterBufferHEVC *)pending_sp->data;
                for (uint32_t j = 0; j < pending_sp->num_elements; j++) {
                    if (sps[j].slice_data_offset + sps[j].slice_data_size <= total &&
                        sps[j].slice_data_size > 0) {
                        if (!append_annexb_slice(
                                c, &pos, b->data + sps[j].slice_data_offset, sps[j].slice_data_size)) {
                            return VA_STATUS_ERROR_ALLOCATION_FAILED;
                        }
                    }
                }
                pending_sp = NULL;
            } else if (total > 0 && !append_annexb_slice(c, &pos, b->data, total)) {
                return VA_STATUS_ERROR_ALLOCATION_FAILED;
            }
        }
    }
    *out_len = pos;
    return pos > 0 ? VA_STATUS_SUCCESS : VA_STATUS_ERROR_INVALID_BUFFER;
}

static VAStatus pack_passthrough_frame(asl_driver *d, asl_context *c, size_t *out_len, bool *out_key) {
    size_t pos = 0;
    *out_key = false;
    for (uint32_t i = 0; i < c->num_pic_bufs; i++) {
        asl_buffer *b = asl_find_buffer(d, c->pic_bufs[i]);
        if (b && b->type == VASliceDataBufferType) {
            size_t total = (size_t)b->elem_size * b->num_elements;
            if (total > 0 && !append_bytes(c, &pos, b->data, total)) {
                return VA_STATUS_ERROR_ALLOCATION_FAILED;
            }
        }
    }
    *out_len = pos;
    return pos > 0 ? VA_STATUS_SUCCESS : VA_STATUS_ERROR_INVALID_BUFFER;
}

VAStatus asl_vaBeginPicture(VADriverContextP ctx, VAContextID context, VASurfaceID target) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_context *c = asl_find_context(d, context);
    asl_surface *s = asl_find_surface(d, target);
    if (!c || !s) {
        pthread_mutex_unlock(&d->mu);
        return !c ? VA_STATUS_ERROR_INVALID_CONTEXT : VA_STATUS_ERROR_INVALID_SURFACE;
    }
    asl_release_surface_capture(d, s);
    s->owner_ctx = c->id;
    s->state = SURF_IDLE;
    c->cur_target = target;
    c->num_pic_bufs = 0;
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaRenderPicture(
    VADriverContextP ctx, VAContextID context, VABufferID *buffers, int num_buffers
) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_context *c = asl_find_context(d, context);
    if (!c) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_CONTEXT;
    }
    for (int i = 0; i < num_buffers && c->num_pic_bufs < MAX_RENDER_BUFS; i++) {
        c->pic_bufs[c->num_pic_bufs++] = buffers[i];
    }
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaEndPicture(VADriverContextP ctx, VAContextID context) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_context *c = asl_find_context(d, context);
    if (!c) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_CONTEXT;
    }
    asl_surface *s = asl_find_surface(d, c->cur_target);
    if (!s) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_SURFACE;
    }
    if (!c->dec_open) {
        uint32_t out_fcc = asl_profile_to_v4l2_fourcc(c->profile);
        uint32_t cap_fcc =
            (c->rt_format == VA_RT_FORMAT_YUV420_10) ? V4L2_PIX_FMT_P010 : V4L2_PIX_FMT_NV12;
        if (asl_v4l2_open(&c->dec, out_fcc, cap_fcc, c->width, c->height, c->num_targets + 8u) < 0) {
            pthread_mutex_unlock(&d->mu);
            return VA_STATUS_ERROR_OPERATION_FAILED;
        }
        c->dec_open = true;
    }

    size_t frame_len = 0;
    bool keyframe = false;
    uint32_t out_fcc = asl_profile_to_v4l2_fourcc(c->profile);
    VAStatus st = (out_fcc == V4L2_PIX_FMT_H264)   ? pack_h264_frame(d, c, &frame_len, &keyframe)
                  : (out_fcc == V4L2_PIX_FMT_HEVC) ? pack_hevc_frame(d, c, &frame_len, &keyframe)
                                                   : pack_passthrough_frame(d, c, &frame_len, &keyframe);
    c->num_pic_bufs = 0;
    if (st != VA_STATUS_SUCCESS) {
        pthread_mutex_unlock(&d->mu);
        return st;
    }

    c->submit_gen++;
    int64_t pts = ((int64_t)c->submit_gen << 24) | (int64_t)(s->id & 0xffffffu);
    s->pending_pts = pts;
    s->state = SURF_DECODING;
    if (asl_v4l2_submit_frame(&c->dec, c->staging, frame_len, pts, keyframe) < 0) {
        s->state = SURF_IDLE;
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_DECODING_ERROR;
    }
    poll_ready_captures(d, c, 0);
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_sync_surface_locked(asl_driver *d, asl_surface *s) {
    if (s->state == SURF_READY || s->state == SURF_IDLE) {
        return VA_STATUS_SUCCESS;
    }
    asl_context *c = asl_find_context(d, s->owner_ctx);
    if (!c || !c->dec_open) {
        return VA_STATUS_ERROR_INVALID_SURFACE;
    }
    int idle_polls = 0;
    bool drained = false;
    while (s->state == SURF_DECODING) {
        asl_v4l2_frame f;
        int rc = asl_v4l2_dequeue_frame(&c->dec, &f, 50);
        if (rc == 1) {
            bind_dequeued_frame(d, c, &f);
            idle_polls = 0;
        } else if (rc < 0) {
            break;
        } else {
            idle_polls++;
            if (!drained && idle_polls >= 8) {
                (void)asl_v4l2_drain(&c->dec);
                drained = true;
            }
            if (idle_polls >= 60) {
                return VA_STATUS_ERROR_TIMEDOUT;
            }
        }
    }
    return s->state == SURF_READY ? VA_STATUS_SUCCESS : VA_STATUS_ERROR_DECODING_ERROR;
}

VAStatus asl_vaSyncSurface(VADriverContextP ctx, VASurfaceID target) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_surface *s = asl_find_surface(d, target);
    if (!s) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_SURFACE;
    }
    VAStatus st = asl_sync_surface_locked(d, s);
    pthread_mutex_unlock(&d->mu);
    return st;
}

VAStatus asl_vaSyncSurface2(VADriverContextP ctx, VASurfaceID target, uint64_t timeout_ns) {
    (void)timeout_ns;
    return asl_vaSyncSurface(ctx, target);
}

VAStatus asl_vaQuerySurfaceStatus(VADriverContextP ctx, VASurfaceID target, VASurfaceStatus *status) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_surface *s = asl_find_surface(d, target);
    if (!s) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_SURFACE;
    }
    if (s->state == SURF_DECODING) {
        asl_context *c = asl_find_context(d, s->owner_ctx);
        if (c && c->dec_open) {
            poll_ready_captures(d, c, 0);
        }
    }
    *status = (s->state == SURF_DECODING) ? VASurfaceRendering : VASurfaceReady;
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaExportSurfaceHandle(
    VADriverContextP ctx, VASurfaceID surface_id, uint32_t mem_type, uint32_t flags, void *descriptor
) {
    if (mem_type != VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2 || !descriptor) {
        return VA_STATUS_ERROR_UNSUPPORTED_MEMORY_TYPE;
    }
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_surface *s = asl_find_surface(d, surface_id);
    if (!s) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_SURFACE;
    }
    int dmabuf_fd = -1;
    asl_v4l2_frame f;
    memset(&f, 0, sizeof(f));
    if (s->state == SURF_IDLE && !s->has_cap) {
        /* Format-probing clients (e.g. mpv --vo=dmabuf-wayland) export freshly created
         * idle surfaces before decoding any frame to inspect DRM_PRIME_2 plane layouts. */
        bool p010 = (s->rt_format == VA_RT_FORMAT_YUV420_10);
        uint32_t w = s->width > 0 ? s->width : 16u;
        uint32_t h = s->height > 0 ? s->height : 16u;
        uint32_t stride = p010 ? (w * 2u) : w;
        uint32_t uv_off = stride * h;
        uint32_t sz = uv_off + stride * ((h + 1u) / 2u);
        pthread_mutex_unlock(&d->mu);
        dmabuf_fd = memfd_create("asl-va-probe", MFD_CLOEXEC);
        if (dmabuf_fd < 0 || ftruncate(dmabuf_fd, (off_t)sz) < 0) {
            if (dmabuf_fd >= 0) {
                close(dmabuf_fd);
            }
            return VA_STATUS_ERROR_OPERATION_FAILED;
        }
        f.width = w;
        f.height = h;
        f.crop_w = w;
        f.crop_h = h;
        f.stride_y = stride;
        f.stride_uv = stride;
        f.uv_offset = uv_off;
        f.sizeimage = sz;
        f.fourcc = p010 ? V4L2_PIX_FMT_P010 : V4L2_PIX_FMT_NV12;
    } else {
        VAStatus st = asl_sync_surface_locked(d, s);
        if (st != VA_STATUS_SUCCESS || !s->has_cap) {
            pthread_mutex_unlock(&d->mu);
            return st == VA_STATUS_SUCCESS ? VA_STATUS_ERROR_INVALID_SURFACE : st;
        }
        asl_context *c = asl_find_context(d, s->owner_ctx);
        if (!c || !c->dec_open) {
            pthread_mutex_unlock(&d->mu);
            return VA_STATUS_ERROR_INVALID_CONTEXT;
        }
        dmabuf_fd = asl_v4l2_export_capture_dmabuf(&c->dec, s->frame.cap_index);
        f = s->frame;
        pthread_mutex_unlock(&d->mu);
        if (dmabuf_fd < 0) {
            return VA_STATUS_ERROR_OPERATION_FAILED;
        }
    }

    bool is_p010 = (f.fourcc == V4L2_PIX_FMT_P010);
    VADRMPRIMESurfaceDescriptor *desc = (VADRMPRIMESurfaceDescriptor *)descriptor;
    memset(desc, 0, sizeof(*desc));
    desc->fourcc = is_p010 ? VA_FOURCC_P010 : VA_FOURCC_NV12;
    desc->width = f.crop_w ? f.crop_w : f.width;
    desc->height = f.crop_h ? f.crop_h : f.height;
    desc->num_objects = 1;
    desc->objects[0].fd = dmabuf_fd;
    desc->objects[0].size = f.sizeimage;
    desc->objects[0].drm_format_modifier = 0;

    if (flags & VA_EXPORT_SURFACE_SEPARATE_LAYERS) {
        desc->num_layers = 2;
        desc->layers[0].drm_format = is_p010 ? DRM_FORMAT_R16 : DRM_FORMAT_R8;
        desc->layers[0].num_planes = 1;
        desc->layers[0].object_index[0] = 0;
        desc->layers[0].offset[0] = 0;
        desc->layers[0].pitch[0] = f.stride_y;

        desc->layers[1].drm_format = is_p010 ? DRM_FORMAT_GR1616 : DRM_FORMAT_GR88;
        desc->layers[1].num_planes = 1;
        desc->layers[1].object_index[0] = 0;
        desc->layers[1].offset[0] = f.uv_offset;
        desc->layers[1].pitch[0] = f.stride_uv;
    } else {
        desc->num_layers = 1;
        desc->layers[0].drm_format = is_p010 ? DRM_FORMAT_P010 : DRM_FORMAT_NV12;
        desc->layers[0].num_planes = 2;
        desc->layers[0].object_index[0] = 0;
        desc->layers[0].offset[0] = 0;
        desc->layers[0].pitch[0] = f.stride_y;
        desc->layers[0].object_index[1] = 0;
        desc->layers[0].offset[1] = f.uv_offset;
        desc->layers[0].pitch[1] = f.stride_uv;
    }
    return VA_STATUS_SUCCESS;
}
