/* Core VA-API driver entrypoints, config/surface/context/buffer management. */
#include "va_internal.h"

#include <linux/videodev2.h>
#include <stdlib.h>
#include <string.h>
#include <va/va_drmcommon.h>

#ifndef V4L2_PIX_FMT_AV1
#define V4L2_PIX_FMT_AV1 v4l2_fourcc('A', 'V', '0', '1')
#endif

static bool profile_supported(const asl_v4l2_caps *c, VAProfile p) {
    switch (p) {
        case VAProfileH264ConstrainedBaseline:
        case VAProfileH264Main:
        case VAProfileH264High:
            return c->has_h264;
        case VAProfileHEVCMain:
            return c->has_hevc;
        case VAProfileHEVCMain10:
            return c->has_hevc && c->has_p010;
        case VAProfileVP8Version0_3:
            return c->has_vp8;
        case VAProfileVP9Profile0:
            return c->has_vp9;
        case VAProfileVP9Profile2:
            return c->has_vp9 && c->has_p010;
        case VAProfileAV1Profile0:
            return c->has_av1;
        default:
            return false;
    }
}

uint32_t asl_profile_to_v4l2_fourcc(VAProfile p) {
    switch (p) {
        case VAProfileH264ConstrainedBaseline:
        case VAProfileH264Baseline:
        case VAProfileH264Main:
        case VAProfileH264High:
            return V4L2_PIX_FMT_H264;
        case VAProfileHEVCMain:
        case VAProfileHEVCMain10:
            return V4L2_PIX_FMT_HEVC;
        case VAProfileVP8Version0_3:
            return V4L2_PIX_FMT_VP8;
        case VAProfileVP9Profile0:
        case VAProfileVP9Profile2:
            return V4L2_PIX_FMT_VP9;
        case VAProfileAV1Profile0:
            return V4L2_PIX_FMT_AV1;
        default:
            return 0;
    }
}

static void profile_max_dims(const asl_v4l2_caps *c, VAProfile p, uint32_t *w, uint32_t *h) {
    switch (asl_profile_to_v4l2_fourcc(p)) {
        case V4L2_PIX_FMT_H264: *w = c->max_w_h264; *h = c->max_h_h264; return;
        case V4L2_PIX_FMT_HEVC: *w = c->max_w_hevc; *h = c->max_h_hevc; return;
        case V4L2_PIX_FMT_VP8:  *w = c->max_w_vp8;  *h = c->max_h_vp8;  return;
        case V4L2_PIX_FMT_VP9:  *w = c->max_w_vp9;  *h = c->max_h_vp9;  return;
        case V4L2_PIX_FMT_AV1:  *w = c->max_w_av1;  *h = c->max_h_av1;  return;
        default:                *w = 3840;          *h = 2160;          return;
    }
}

asl_config *asl_find_config(asl_driver *d, VAConfigID id) {
    for (int i = 0; i < MAX_CONFIGS; i++) {
        if (d->configs[i].used && d->configs[i].id == id) {
            return &d->configs[i];
        }
    }
    return NULL;
}

asl_surface *asl_find_surface(asl_driver *d, VASurfaceID id) {
    for (int i = 0; i < MAX_SURFACES; i++) {
        if (d->surfaces[i].used && d->surfaces[i].id == id) {
            return &d->surfaces[i];
        }
    }
    return NULL;
}

asl_context *asl_find_context(asl_driver *d, VAContextID id) {
    for (int i = 0; i < MAX_CONTEXTS; i++) {
        if (d->contexts[i].used && d->contexts[i].id == id) {
            return &d->contexts[i];
        }
    }
    return NULL;
}

asl_buffer *asl_find_buffer(asl_driver *d, VABufferID id) {
    for (int i = 0; i < MAX_BUFFERS; i++) {
        if (d->buffers[i].used && d->buffers[i].id == id) {
            return &d->buffers[i];
        }
    }
    return NULL;
}

asl_image *asl_find_image(asl_driver *d, VAImageID id) {
    for (int i = 0; i < MAX_IMAGES; i++) {
        if (d->images[i].used && d->images[i].id == id) {
            return &d->images[i];
        }
    }
    return NULL;
}

void asl_release_surface_capture(asl_driver *d, asl_surface *s) {
    if (!s->has_cap) {
        return;
    }
    asl_context *c = asl_find_context(d, s->owner_ctx);
    if (c && c->dec_open) {
        (void)asl_v4l2_requeue_capture(&c->dec, s->frame.cap_index);
    }
    s->has_cap = false;
}

static VAStatus asl_vaTerminate(VADriverContextP ctx) {
    asl_driver *d = asl_get_drv(ctx);
    if (!d) {
        return VA_STATUS_SUCCESS;
    }
    pthread_mutex_lock(&d->mu);
    for (int i = 0; i < MAX_CONTEXTS; i++) {
        if (d->contexts[i].used) {
            if (d->contexts[i].dec_open) {
                asl_v4l2_close(&d->contexts[i].dec);
            }
            free(d->contexts[i].staging);
        }
    }
    for (int i = 0; i < MAX_BUFFERS; i++) {
        if (d->buffers[i].used) {
            free(d->buffers[i].data);
        }
    }
    pthread_mutex_unlock(&d->mu);
    pthread_mutex_destroy(&d->mu);
    free(d);
    ctx->pDriverData = NULL;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaQueryConfigProfiles(VADriverContextP ctx, VAProfile *list, int *num) {
    asl_driver *d = asl_get_drv(ctx);
    static const VAProfile kAll[] = {
        VAProfileH264ConstrainedBaseline,
        VAProfileH264Main,
        VAProfileH264High,
        VAProfileHEVCMain,
        VAProfileHEVCMain10,
        VAProfileVP8Version0_3,
        VAProfileVP9Profile0,
        VAProfileVP9Profile2,
        VAProfileAV1Profile0,
    };
    int n = 0;
    for (size_t i = 0; i < sizeof(kAll) / sizeof(kAll[0]); i++) {
        if (profile_supported(&d->caps, kAll[i])) {
            list[n++] = kAll[i];
        }
    }
    *num = n;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaQueryConfigEntrypoints(
    VADriverContextP ctx, VAProfile profile, VAEntrypoint *list, int *num
) {
    asl_driver *d = asl_get_drv(ctx);
    if (!profile_supported(&d->caps, profile)) {
        *num = 0;
        return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
    }
    list[0] = VAEntrypointVLD;
    *num = 1;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaGetConfigAttributes(
    VADriverContextP ctx, VAProfile profile, VAEntrypoint ep, VAConfigAttrib *attribs, int num
) {
    asl_driver *d = asl_get_drv(ctx);
    if (!profile_supported(&d->caps, profile)) {
        return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
    }
    if (ep != VAEntrypointVLD) {
        return VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT;
    }
    uint32_t max_w = 3840, max_h = 2160;
    profile_max_dims(&d->caps, profile, &max_w, &max_h);
    bool is_10bit = (profile == VAProfileHEVCMain10 || profile == VAProfileVP9Profile2);
    for (int i = 0; i < num; i++) {
        switch (attribs[i].type) {
            case VAConfigAttribRTFormat:
                attribs[i].value = is_10bit ? VA_RT_FORMAT_YUV420_10 : VA_RT_FORMAT_YUV420;
                break;
            case VAConfigAttribMaxPictureWidth:
                attribs[i].value = max_w;
                break;
            case VAConfigAttribMaxPictureHeight:
                attribs[i].value = max_h;
                break;
            default:
                attribs[i].value = VA_ATTRIB_NOT_SUPPORTED;
                break;
        }
    }
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaCreateConfig(
    VADriverContextP ctx, VAProfile profile, VAEntrypoint ep,
    VAConfigAttrib *attribs, int num_attribs, VAConfigID *config_id
) {
    asl_driver *d = asl_get_drv(ctx);
    if (!profile_supported(&d->caps, profile)) {
        return VA_STATUS_ERROR_UNSUPPORTED_PROFILE;
    }
    if (ep != VAEntrypointVLD) {
        return VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT;
    }
    uint32_t rt_fmt = (profile == VAProfileHEVCMain10 || profile == VAProfileVP9Profile2)
        ? VA_RT_FORMAT_YUV420_10
        : VA_RT_FORMAT_YUV420;
    for (int i = 0; i < num_attribs; i++) {
        if (attribs[i].type == VAConfigAttribRTFormat) {
            rt_fmt = attribs[i].value;
        }
    }
    pthread_mutex_lock(&d->mu);
    for (int i = 0; i < MAX_CONFIGS; i++) {
        if (!d->configs[i].used) {
            d->configs[i].used = true;
            d->configs[i].id = ++d->next_id;
            d->configs[i].profile = profile;
            d->configs[i].entrypoint = ep;
            d->configs[i].rt_format = rt_fmt;
            *config_id = d->configs[i].id;
            pthread_mutex_unlock(&d->mu);
            return VA_STATUS_SUCCESS;
        }
    }
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus asl_vaDestroyConfig(VADriverContextP ctx, VAConfigID config_id) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_config *c = asl_find_config(d, config_id);
    if (c) {
        c->used = false;
    }
    pthread_mutex_unlock(&d->mu);
    return c ? VA_STATUS_SUCCESS : VA_STATUS_ERROR_INVALID_CONFIG;
}

static VAStatus asl_vaQueryConfigAttributes(
    VADriverContextP ctx, VAConfigID config_id, VAProfile *profile,
    VAEntrypoint *ep, VAConfigAttrib *attribs, int *num_attribs
) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_config *c = asl_find_config(d, config_id);
    if (!c) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_CONFIG;
    }
    if (profile) { *profile = c->profile; }
    if (ep) { *ep = c->entrypoint; }
    if (attribs && num_attribs) {
        attribs[0].type = VAConfigAttribRTFormat;
        attribs[0].value = c->rt_format;
        *num_attribs = 1;
    }
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaQuerySurfaceAttributes(
    VADriverContextP ctx, VAConfigID config_id, VASurfaceAttrib *attribs, unsigned int *num_attribs
) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_config *c = asl_find_config(d, config_id);
    if (!c) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_CONFIG;
    }
    VAProfile prof = c->profile;
    bool is_10bit = (c->rt_format == VA_RT_FORMAT_YUV420_10);
    pthread_mutex_unlock(&d->mu);

    uint32_t max_w = 3840, max_h = 2160;
    profile_max_dims(&d->caps, prof, &max_w, &max_h);

    VASurfaceAttrib out[6];
    unsigned int n = 0;
    out[n++] = (VASurfaceAttrib){
        .type = VASurfaceAttribPixelFormat,
        .flags = VA_SURFACE_ATTRIB_GETTABLE | VA_SURFACE_ATTRIB_SETTABLE,
        .value = {.type = VAGenericValueTypeInteger, .value = {.i = is_10bit ? (int)VA_FOURCC_P010 : (int)VA_FOURCC_NV12}},
    };
    out[n++] = (VASurfaceAttrib){
        .type = VASurfaceAttribMinWidth, .flags = VA_SURFACE_ATTRIB_GETTABLE,
        .value = {.type = VAGenericValueTypeInteger, .value = {.i = 16}},
    };
    out[n++] = (VASurfaceAttrib){
        .type = VASurfaceAttribMaxWidth, .flags = VA_SURFACE_ATTRIB_GETTABLE,
        .value = {.type = VAGenericValueTypeInteger, .value = {.i = (int)max_w}},
    };
    out[n++] = (VASurfaceAttrib){
        .type = VASurfaceAttribMinHeight, .flags = VA_SURFACE_ATTRIB_GETTABLE,
        .value = {.type = VAGenericValueTypeInteger, .value = {.i = 16}},
    };
    out[n++] = (VASurfaceAttrib){
        .type = VASurfaceAttribMaxHeight, .flags = VA_SURFACE_ATTRIB_GETTABLE,
        .value = {.type = VAGenericValueTypeInteger, .value = {.i = (int)max_h}},
    };
    out[n++] = (VASurfaceAttrib){
        .type = VASurfaceAttribMemoryType,
        .flags = VA_SURFACE_ATTRIB_GETTABLE | VA_SURFACE_ATTRIB_SETTABLE,
        .value = {.type = VAGenericValueTypeInteger, .value = {.i = VA_SURFACE_ATTRIB_MEM_TYPE_VA | VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2}},
    };

    if (!attribs) {
        *num_attribs = n;
        return VA_STATUS_SUCCESS;
    }
    if (*num_attribs < n) {
        *num_attribs = n;
        return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
    }
    memcpy(attribs, out, n * sizeof(VASurfaceAttrib));
    *num_attribs = n;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaCreateSurfaces2(
    VADriverContextP ctx, unsigned int format, unsigned int width, unsigned int height,
    VASurfaceID *surfaces, unsigned int num_surfaces, VASurfaceAttrib *attribs, unsigned int num_attribs
) {
    (void)attribs; (void)num_attribs;
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    unsigned int created = 0;
    for (int i = 0; i < MAX_SURFACES && created < num_surfaces; i++) {
        if (!d->surfaces[i].used) {
            asl_surface *s = &d->surfaces[i];
            memset(s, 0, sizeof(*s));
            s->used = true;
            s->id = ++d->next_id;
            s->width = width;
            s->height = height;
            s->rt_format = format;
            surfaces[created++] = s->id;
        }
    }
    if (created < num_surfaces) {
        for (unsigned int j = 0; j < created; j++) {
            asl_surface *s = asl_find_surface(d, surfaces[j]);
            if (s) { s->used = false; }
        }
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_ALLOCATION_FAILED;
    }
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaCreateSurfaces(
    VADriverContextP ctx, int w, int h, int format, int num_surfaces, VASurfaceID *surfaces
) {
    return asl_vaCreateSurfaces2(
        ctx, (unsigned int)format, (unsigned int)w, (unsigned int)h, surfaces, (unsigned int)num_surfaces, NULL, 0);
}

static VAStatus asl_vaDestroySurfaces(VADriverContextP ctx, VASurfaceID *list, int num) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    for (int i = 0; i < num; i++) {
        asl_surface *s = asl_find_surface(d, list[i]);
        if (s) {
            asl_release_surface_capture(d, s);
            s->used = false;
        }
    }
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaCreateContext(
    VADriverContextP ctx, VAConfigID config_id, int w, int h, int flag,
    VASurfaceID *render_targets, int num_targets, VAContextID *context
) {
    (void)flag; (void)render_targets;
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_config *cfg = asl_find_config(d, config_id);
    if (!cfg) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_CONFIG;
    }
    for (int i = 0; i < MAX_CONTEXTS; i++) {
        if (!d->contexts[i].used) {
            asl_context *c = &d->contexts[i];
            memset(c, 0, sizeof(*c));
            c->used = true;
            c->id = ++d->next_id;
            c->config_id = config_id;
            c->profile = cfg->profile;
            c->width = (uint32_t)w;
            c->height = (uint32_t)h;
            c->rt_format = cfg->rt_format;
            c->num_targets = num_targets > 0 ? (uint32_t)num_targets : 28;
            c->dec.fd = -1;
            *context = c->id;
            pthread_mutex_unlock(&d->mu);
            return VA_STATUS_SUCCESS;
        }
    }
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

static VAStatus asl_vaDestroyContext(VADriverContextP ctx, VAContextID context_id) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_context *c = asl_find_context(d, context_id);
    if (!c) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_CONTEXT;
    }
    for (int i = 0; i < MAX_SURFACES; i++) {
        if (d->surfaces[i].used && d->surfaces[i].owner_ctx == c->id) {
            d->surfaces[i].has_cap = false;
            d->surfaces[i].owner_ctx = 0;
        }
    }
    if (c->dec_open) {
        asl_v4l2_close(&c->dec);
        c->dec_open = false;
    }
    free(c->staging);
    c->staging = NULL;
    c->used = false;
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaQuerySubpictureFormats(
    VADriverContextP ctx, VAImageFormat *list, unsigned int *flags, unsigned int *num
) {
    (void)ctx; (void)list; (void)flags;
    *num = 0;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaQueryDisplayAttributes(VADriverContextP ctx, VADisplayAttribute *list, int *num) {
    (void)ctx; (void)list;
    *num = 0;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaGetDisplayAttributes(VADriverContextP ctx, VADisplayAttribute *list, int num) {
    (void)ctx; (void)list; (void)num;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_vaSetDisplayAttributes(VADriverContextP ctx, VADisplayAttribute *list, int num) {
    (void)ctx; (void)list; (void)num;
    return VA_STATUS_SUCCESS;
}

static VAStatus asl_va_driver_init(VADriverContextP ctx) {
    if (!ctx || !ctx->vtable) {
        return VA_STATUS_ERROR_INVALID_CONTEXT;
    }
    asl_driver *d = (asl_driver *)calloc(1, sizeof(*d));
    if (!d) {
        return VA_STATUS_ERROR_ALLOCATION_FAILED;
    }
    if (!asl_v4l2_probe_caps(&d->caps)) {
        free(d);
        return VA_STATUS_ERROR_OPERATION_FAILED;
    }
    pthread_mutex_init(&d->mu, NULL);
    d->next_id = 100;

    ctx->version_major = VA_MAJOR_VERSION;
    ctx->version_minor = VA_MINOR_VERSION;
    ctx->max_profiles = 16;
    ctx->max_entrypoints = 2;
    ctx->max_attributes = 8;
    ctx->max_image_formats = 4;
    ctx->max_subpic_formats = 1;
    ctx->max_display_attributes = 1;
    ctx->str_vendor = "ASL Hardware Video Decoder (V4L2 M2M)";
    ctx->pDriverData = d;

    struct VADriverVTable *v = ctx->vtable;
    v->vaTerminate = asl_vaTerminate;
    v->vaQueryConfigProfiles = asl_vaQueryConfigProfiles;
    v->vaQueryConfigEntrypoints = asl_vaQueryConfigEntrypoints;
    v->vaGetConfigAttributes = asl_vaGetConfigAttributes;
    v->vaCreateConfig = asl_vaCreateConfig;
    v->vaDestroyConfig = asl_vaDestroyConfig;
    v->vaQueryConfigAttributes = asl_vaQueryConfigAttributes;
    v->vaCreateSurfaces = asl_vaCreateSurfaces;
    v->vaCreateSurfaces2 = asl_vaCreateSurfaces2;
    v->vaDestroySurfaces = asl_vaDestroySurfaces;
    v->vaQuerySurfaceAttributes = asl_vaQuerySurfaceAttributes;
    v->vaCreateContext = asl_vaCreateContext;
    v->vaDestroyContext = asl_vaDestroyContext;
    v->vaCreateBuffer = asl_vaCreateBuffer;
    v->vaBufferSetNumElements = asl_vaBufferSetNumElements;
    v->vaMapBuffer = asl_vaMapBuffer;
    v->vaUnmapBuffer = asl_vaUnmapBuffer;
    v->vaDestroyBuffer = asl_vaDestroyBuffer;
    v->vaBufferInfo = asl_vaBufferInfo;
    v->vaBeginPicture = asl_vaBeginPicture;
    v->vaRenderPicture = asl_vaRenderPicture;
    v->vaEndPicture = asl_vaEndPicture;
    v->vaSyncSurface = asl_vaSyncSurface;
    v->vaSyncSurface2 = asl_vaSyncSurface2;
    v->vaQuerySurfaceStatus = asl_vaQuerySurfaceStatus;
    v->vaQuerySurfaceError = asl_vaQuerySurfaceError;
    v->vaPutSurface = asl_vaPutSurface;
    v->vaExportSurfaceHandle = asl_vaExportSurfaceHandle;
    v->vaQueryImageFormats = asl_vaQueryImageFormats;
    v->vaCreateImage = asl_vaCreateImage;
    v->vaDeriveImage = asl_vaDeriveImage;
    v->vaDestroyImage = asl_vaDestroyImage;
    v->vaSetImagePalette = asl_vaSetImagePalette;
    v->vaGetImage = asl_vaGetImage;
    v->vaPutImage = asl_vaPutImage;
    v->vaQuerySubpictureFormats = asl_vaQuerySubpictureFormats;
    v->vaCreateSubpicture = asl_vaCreateSubpicture;
    v->vaDestroySubpicture = asl_vaDestroySubpicture;
    v->vaSetSubpictureImage = asl_vaSetSubpictureImage;
    v->vaSetSubpictureChromakey = asl_vaSetSubpictureChromakey;
    v->vaSetSubpictureGlobalAlpha = asl_vaSetSubpictureGlobalAlpha;
    v->vaAssociateSubpicture = asl_vaAssociateSubpicture;
    v->vaDeassociateSubpicture = asl_vaDeassociateSubpicture;
    v->vaQueryDisplayAttributes = asl_vaQueryDisplayAttributes;
    v->vaGetDisplayAttributes = asl_vaGetDisplayAttributes;
    v->vaSetDisplayAttributes = asl_vaSetDisplayAttributes;
    return VA_STATUS_SUCCESS;
}

#define DEFINE_VA_INIT(minor)                                                     \
    __attribute__((visibility("default")))                                        \
    VAStatus __vaDriverInit_1_##minor(VADriverContextP ctx) {                     \
        return asl_va_driver_init(ctx);                                           \
    }

DEFINE_VA_INIT(10)
DEFINE_VA_INIT(11)
DEFINE_VA_INIT(12)
DEFINE_VA_INIT(13)
DEFINE_VA_INIT(14)
DEFINE_VA_INIT(15)
DEFINE_VA_INIT(16)
DEFINE_VA_INIT(17)
DEFINE_VA_INIT(18)
DEFINE_VA_INIT(19)
DEFINE_VA_INIT(20)
DEFINE_VA_INIT(21)
DEFINE_VA_INIT(22)
DEFINE_VA_INIT(23)
DEFINE_VA_INIT(24)
DEFINE_VA_INIT(25)
