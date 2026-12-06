/* Internal structures and cross-module helpers for asl_drv_video.so. */
#ifndef ASL_VAAPI_INTERNAL_H
#define ASL_VAAPI_INTERNAL_H

#include "v4l2_client.h"

#include <pthread.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <va/va.h>
#include <va/va_backend.h>

#define MAX_CONFIGS 16
#define MAX_SURFACES 128
#define MAX_CONTEXTS 16
#define MAX_BUFFERS 512
#define MAX_IMAGES 64
#define MAX_RENDER_BUFS 64

typedef enum {
    SURF_IDLE = 0,
    SURF_DECODING = 1,
    SURF_READY = 2,
} surf_state;

typedef struct {
    bool used;
    VAConfigID id;
    VAProfile profile;
    VAEntrypoint entrypoint;
    uint32_t rt_format;
} asl_config;

typedef struct {
    bool used;
    VASurfaceID id;
    uint32_t width;
    uint32_t height;
    uint32_t rt_format;
    surf_state state;
    VAContextID owner_ctx;
    int64_t pending_pts;
    bool has_cap;
    asl_v4l2_frame frame;
} asl_surface;

typedef struct {
    bool used;
    VABufferID id;
    VAContextID ctx_id;
    VABufferType type;
    uint32_t elem_size;
    uint32_t num_elements;
    size_t alloc_size;
    uint8_t *data;
} asl_buffer;

typedef struct {
    bool used;
    VAImageID id;
    VABufferID buf_id;
    VAImageFormat format;
    uint32_t width;
    uint32_t height;
} asl_image;

typedef struct {
    bool used;
    VAContextID id;
    VAConfigID config_id;
    VAProfile profile;
    uint32_t width;
    uint32_t height;
    uint32_t rt_format;
    uint32_t num_targets;
    asl_v4l2_decoder dec;
    bool dec_open;
    uint32_t submit_gen;

    VASurfaceID cur_target;
    VABufferID pic_bufs[MAX_RENDER_BUFS];
    uint32_t num_pic_bufs;

    uint8_t last_vps[256];
    size_t last_vps_len;
    uint8_t last_sps[512];
    size_t last_sps_len;
    uint8_t last_pps[512];
    size_t last_pps_len;
    uint8_t last_def_l0;
    uint8_t last_def_l1;

    uint8_t *staging;
    size_t staging_cap;
} asl_context;

typedef struct {
    pthread_mutex_t mu;
    asl_v4l2_caps caps;
    uint32_t next_id;
    asl_config configs[MAX_CONFIGS];
    asl_surface surfaces[MAX_SURFACES];
    asl_context contexts[MAX_CONTEXTS];
    asl_buffer buffers[MAX_BUFFERS];
    asl_image images[MAX_IMAGES];
} asl_driver;

static inline asl_driver *asl_get_drv(VADriverContextP ctx) {
    return (asl_driver *)ctx->pDriverData;
}

uint32_t asl_profile_to_v4l2_fourcc(VAProfile p);
asl_config *asl_find_config(asl_driver *d, VAConfigID id);
asl_surface *asl_find_surface(asl_driver *d, VASurfaceID id);
asl_context *asl_find_context(asl_driver *d, VAContextID id);
asl_buffer *asl_find_buffer(asl_driver *d, VABufferID id);
asl_image *asl_find_image(asl_driver *d, VAImageID id);
void asl_release_surface_capture(asl_driver *d, asl_surface *s);

VAStatus asl_vaCreateBuffer(
    VADriverContextP ctx,
    VAContextID context,
    VABufferType type,
    unsigned int size,
    unsigned int num_elements,
    void *data,
    VABufferID *buf_id
);
VAStatus asl_vaBufferSetNumElements(VADriverContextP ctx, VABufferID buf_id, unsigned int num);
VAStatus asl_vaMapBuffer(VADriverContextP ctx, VABufferID buf_id, void **pbuf);
VAStatus asl_vaUnmapBuffer(VADriverContextP ctx, VABufferID buf_id);
VAStatus asl_vaDestroyBuffer(VADriverContextP ctx, VABufferID buf_id);
VAStatus asl_vaBufferInfo(
    VADriverContextP ctx, VABufferID buf_id, VABufferType *type, unsigned int *size, unsigned int *num
);

/* va_picture.c */
VAStatus asl_sync_surface_locked(asl_driver *d, asl_surface *s);
VAStatus asl_vaBeginPicture(VADriverContextP ctx, VAContextID context, VASurfaceID target);
VAStatus asl_vaRenderPicture(
    VADriverContextP ctx, VAContextID context, VABufferID *buffers, int num_buffers
);
VAStatus asl_vaEndPicture(VADriverContextP ctx, VAContextID context);
VAStatus asl_vaSyncSurface(VADriverContextP ctx, VASurfaceID target);
VAStatus asl_vaSyncSurface2(VADriverContextP ctx, VASurfaceID target, uint64_t timeout_ns);
VAStatus asl_vaQuerySurfaceStatus(VADriverContextP ctx, VASurfaceID target, VASurfaceStatus *status);
VAStatus asl_vaExportSurfaceHandle(
    VADriverContextP ctx, VASurfaceID surface_id, uint32_t mem_type, uint32_t flags, void *descriptor
);

/* va_image.c */
VAStatus asl_vaQueryImageFormats(VADriverContextP ctx, VAImageFormat *list, int *num);
VAStatus asl_vaCreateImage(
    VADriverContextP ctx, VAImageFormat *format, int width, int height, VAImage *image
);
VAStatus asl_vaDeriveImage(VADriverContextP ctx, VASurfaceID surface, VAImage *image);
VAStatus asl_vaDestroyImage(VADriverContextP ctx, VAImageID image_id);
VAStatus asl_vaGetImage(
    VADriverContextP ctx,
    VASurfaceID surface,
    int x,
    int y,
    unsigned int width,
    unsigned int height,
    VAImageID image_id
);
VAStatus asl_vaPutImage(
    VADriverContextP ctx,
    VASurfaceID s,
    VAImageID i,
    int sx, int sy, unsigned int sw, unsigned int sh,
    int dx, int dy, unsigned int dw, unsigned int dh
);
VAStatus asl_vaSetImagePalette(VADriverContextP ctx, VAImageID image, unsigned char *palette);
VAStatus asl_vaQuerySurfaceError(
    VADriverContextP ctx, VASurfaceID surface, VAStatus error_status, void **error_info
);
VAStatus asl_vaPutSurface(
    VADriverContextP ctx, VASurfaceID surface, void *draw,
    short sx, short sy, unsigned short sw, unsigned short sh,
    short dx, short dy, unsigned short dw, unsigned short dh,
    VARectangle *cliprects, unsigned int num_cliprects, unsigned int flags
);
VAStatus asl_vaCreateSubpicture(VADriverContextP ctx, VAImageID image, VASubpictureID *subpicture);
VAStatus asl_vaDestroySubpicture(VADriverContextP ctx, VASubpictureID subpicture);
VAStatus asl_vaSetSubpictureImage(VADriverContextP ctx, VASubpictureID subpicture, VAImageID image);
VAStatus asl_vaSetSubpictureChromakey(
    VADriverContextP ctx, VASubpictureID subpicture,
    unsigned int cmin, unsigned int cmax, unsigned int cmask
);
VAStatus asl_vaSetSubpictureGlobalAlpha(
    VADriverContextP ctx, VASubpictureID subpicture, float global_alpha
);
VAStatus asl_vaAssociateSubpicture(
    VADriverContextP ctx, VASubpictureID subpicture, VASurfaceID *targets, int num_targets,
    short sx, short sy, unsigned short sw, unsigned short sh,
    short dx, short dy, unsigned short dw, unsigned short dh, unsigned int flags
);
VAStatus asl_vaDeassociateSubpicture(
    VADriverContextP ctx, VASubpictureID subpicture, VASurfaceID *targets, int num_targets
);

#endif /* ASL_VAAPI_INTERNAL_H */
