/* VABuffer and VAImage management plus on-demand CPU NV12/P010 readback via dma-buf mmap. */
#include "va_internal.h"

#include <errno.h>
#include <linux/dma-buf.h>
#include <linux/videodev2.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#ifndef V4L2_PIX_FMT_P010
#define V4L2_PIX_FMT_P010 v4l2_fourcc('P', '0', '1', '0')
#endif

static int dmabuf_sync(int fd, uint64_t flags) {
    struct dma_buf_sync sync = {.flags = flags};
    int rc;
    do {
        rc = ioctl(fd, DMA_BUF_IOCTL_SYNC, &sync);
    } while (rc < 0 && errno == EINTR);
    return rc;
}

VAStatus asl_vaCreateBuffer(
    VADriverContextP ctx, VAContextID context, VABufferType type,
    unsigned int size, unsigned int num_elements, void *data, VABufferID *buf_id
) {
    asl_driver *d = asl_get_drv(ctx);
    size_t total = (size_t)size * (size_t)(num_elements ? num_elements : 1u);
    if (total == 0) {
        total = 1;
    }
    uint8_t *mem = (uint8_t *)calloc(1, total);
    if (!mem) {
        return VA_STATUS_ERROR_ALLOCATION_FAILED;
    }
    if (data && size > 0 && num_elements > 0) {
        memcpy(mem, data, (size_t)size * num_elements);
    }
    pthread_mutex_lock(&d->mu);
    for (int i = 0; i < MAX_BUFFERS; i++) {
        if (!d->buffers[i].used) {
            asl_buffer *b = &d->buffers[i];
            b->used = true;
            b->id = ++d->next_id;
            b->ctx_id = context;
            b->type = type;
            b->elem_size = size;
            b->num_elements = num_elements;
            b->alloc_size = total;
            b->data = mem;
            *buf_id = b->id;
            pthread_mutex_unlock(&d->mu);
            return VA_STATUS_SUCCESS;
        }
    }
    pthread_mutex_unlock(&d->mu);
    free(mem);
    return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

VAStatus asl_vaBufferSetNumElements(VADriverContextP ctx, VABufferID buf_id, unsigned int num) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_buffer *b = asl_find_buffer(d, buf_id);
    if (!b) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_BUFFER;
    }
    if ((size_t)b->elem_size * num > b->alloc_size) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_PARAMETER;
    }
    b->num_elements = num;
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaMapBuffer(VADriverContextP ctx, VABufferID buf_id, void **pbuf) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_buffer *b = asl_find_buffer(d, buf_id);
    if (!b) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_BUFFER;
    }
    *pbuf = b->data;
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaUnmapBuffer(VADriverContextP ctx, VABufferID buf_id) {
    (void)ctx;
    (void)buf_id;
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaDestroyBuffer(VADriverContextP ctx, VABufferID buf_id) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_buffer *b = asl_find_buffer(d, buf_id);
    if (!b) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_BUFFER;
    }
    free(b->data);
    b->data = NULL;
    b->used = false;
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaBufferInfo(
    VADriverContextP ctx, VABufferID buf_id, VABufferType *type, unsigned int *size, unsigned int *num
) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_buffer *b = asl_find_buffer(d, buf_id);
    if (!b) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_BUFFER;
    }
    if (type) { *type = b->type; }
    if (size) { *size = b->elem_size; }
    if (num) { *num = b->num_elements; }
    pthread_mutex_unlock(&d->mu);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaQueryImageFormats(VADriverContextP ctx, VAImageFormat *list, int *num) {
    asl_driver *d = asl_get_drv(ctx);
    int n = 0;
    memset(&list[n], 0, sizeof(list[n]));
    list[n].fourcc = VA_FOURCC_NV12;
    list[n].byte_order = VA_LSB_FIRST;
    list[n].bits_per_pixel = 12;
    n++;
    if (d->caps.has_p010) {
        memset(&list[n], 0, sizeof(list[n]));
        list[n].fourcc = VA_FOURCC_P010;
        list[n].byte_order = VA_LSB_FIRST;
        list[n].bits_per_pixel = 24;
        n++;
    }
    *num = n;
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaCreateImage(
    VADriverContextP ctx, VAImageFormat *format, int width, int height, VAImage *image
) {
    if (!format || !image || width <= 0 || height <= 0) {
        return VA_STATUS_ERROR_INVALID_PARAMETER;
    }
    if (format->fourcc != VA_FOURCC_NV12 && format->fourcc != VA_FOURCC_P010) {
        return VA_STATUS_ERROR_INVALID_IMAGE_FORMAT;
    }
    uint32_t w = (uint32_t)((width + 1) & ~1);
    uint32_t h = (uint32_t)((height + 1) & ~1);
    uint32_t bpp = (format->fourcc == VA_FOURCC_P010) ? 2u : 1u;
    uint32_t pitch = w * bpp;
    uint32_t y_size = pitch * h;
    uint32_t total = y_size + pitch * (h / 2u);

    VABufferID buf_id = VA_INVALID_ID;
    VAStatus st = asl_vaCreateBuffer(ctx, 0, VAImageBufferType, total, 1, NULL, &buf_id);
    if (st != VA_STATUS_SUCCESS) {
        return st;
    }
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    for (int i = 0; i < MAX_IMAGES; i++) {
        if (!d->images[i].used) {
            asl_image *img = &d->images[i];
            img->used = true;
            img->id = ++d->next_id;
            img->buf_id = buf_id;
            img->format = *format;
            img->width = w;
            img->height = h;
            memset(image, 0, sizeof(*image));
            image->image_id = img->id;
            image->buf = buf_id;
            image->format = *format;
            image->width = (unsigned short)width;
            image->height = (unsigned short)height;
            image->data_size = total;
            image->num_planes = 2;
            image->pitches[0] = pitch;
            image->pitches[1] = pitch;
            image->offsets[0] = 0;
            image->offsets[1] = y_size;
            pthread_mutex_unlock(&d->mu);
            return VA_STATUS_SUCCESS;
        }
    }
    pthread_mutex_unlock(&d->mu);
    (void)asl_vaDestroyBuffer(ctx, buf_id);
    return VA_STATUS_ERROR_MAX_NUM_EXCEEDED;
}

VAStatus asl_vaDeriveImage(VADriverContextP ctx, VASurfaceID surface, VAImage *image) {
    (void)ctx;
    (void)surface;
    (void)image;
    return VA_STATUS_ERROR_OPERATION_FAILED;
}

VAStatus asl_vaDestroyImage(VADriverContextP ctx, VAImageID image_id) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_image *img = asl_find_image(d, image_id);
    if (!img) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_IMAGE;
    }
    VABufferID bid = img->buf_id;
    img->used = false;
    pthread_mutex_unlock(&d->mu);
    (void)asl_vaDestroyBuffer(ctx, bid);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaGetImage(
    VADriverContextP ctx,
    VASurfaceID surface,
    int x,
    int y,
    unsigned int width,
    unsigned int height,
    VAImageID image_id
) {
    asl_driver *d = asl_get_drv(ctx);
    pthread_mutex_lock(&d->mu);
    asl_surface *s = asl_find_surface(d, surface);
    asl_image *img = asl_find_image(d, image_id);
    if (!s || !img) {
        pthread_mutex_unlock(&d->mu);
        return !s ? VA_STATUS_ERROR_INVALID_SURFACE : VA_STATUS_ERROR_INVALID_IMAGE;
    }
    VAStatus st = asl_sync_surface_locked(d, s);
    if (st != VA_STATUS_SUCCESS || !s->has_cap) {
        pthread_mutex_unlock(&d->mu);
        return st == VA_STATUS_SUCCESS ? VA_STATUS_ERROR_INVALID_SURFACE : st;
    }
    asl_context *c = asl_find_context(d, s->owner_ctx);
    asl_buffer *dst_buf = asl_find_buffer(d, img->buf_id);
    if (!c || !c->dec_open || !dst_buf) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_BUFFER;
    }
    uint32_t expected_va_fourcc =
        (s->frame.fourcc == V4L2_PIX_FMT_P010) ? VA_FOURCC_P010 : VA_FOURCC_NV12;
    if (img->format.fourcc != expected_va_fourcc) {
        pthread_mutex_unlock(&d->mu);
        return VA_STATUS_ERROR_INVALID_IMAGE_FORMAT;
    }
    int dmabuf_fd = asl_v4l2_export_capture_dmabuf(&c->dec, s->frame.cap_index);
    asl_v4l2_frame f = s->frame;
    uint32_t img_w = img->width;
    uint32_t img_h = img->height;
    uint8_t *dst = dst_buf->data;
    pthread_mutex_unlock(&d->mu);

    if (dmabuf_fd < 0) {
        return VA_STATUS_ERROR_OPERATION_FAILED;
    }
    size_t map_len = (size_t)f.uv_offset + (size_t)f.stride_uv * (f.height / 2u);
    if (map_len < f.sizeimage) {
        map_len = f.sizeimage;
    }
    uint8_t *src = (uint8_t *)mmap(NULL, map_len, PROT_READ, MAP_SHARED, dmabuf_fd, 0);
    if (src == MAP_FAILED) {
        close(dmabuf_fd);
        return VA_STATUS_ERROR_OPERATION_FAILED;
    }
    int sync_rc = dmabuf_sync(dmabuf_fd, DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ);
    if (sync_rc < 0 && errno != ENOTTY && errno != EINVAL) {
        munmap(src, map_len);
        close(dmabuf_fd);
        return VA_STATUS_ERROR_OPERATION_FAILED;
    }

    uint32_t copy_w = width < img_w ? width : img_w;
    if (x >= 0 && (uint32_t)x + copy_w > f.width) {
        copy_w = f.width > (uint32_t)x ? f.width - (uint32_t)x : 0;
    }
    uint32_t copy_h = height < img_h ? height : img_h;
    if (y >= 0 && (uint32_t)y + copy_h > f.height) {
        copy_h = f.height > (uint32_t)y ? f.height - (uint32_t)y : 0;
    }
    uint32_t ux = x > 0 ? (uint32_t)x : 0;
    uint32_t uy = y > 0 ? (uint32_t)y : 0;
    uint32_t bpp = (f.fourcc == V4L2_PIX_FMT_P010) ? 2u : 1u;
    size_t dst_pitch = (size_t)img_w * bpp;
    size_t row_bytes = (size_t)copy_w * bpp;
    size_t x_bytes = (size_t)ux * bpp;
    size_t uv_x_bytes = (size_t)(ux & ~1u) * bpp;
    for (uint32_t r = 0; r < copy_h; r++) {
        memcpy(
            dst + (size_t)r * dst_pitch,
            src + (size_t)(uy + r) * f.stride_y + x_bytes,
            row_bytes);
    }
    uint8_t *dst_uv = dst + dst_pitch * img_h;
    const uint8_t *src_uv = src + f.uv_offset;
    for (uint32_t r = 0; r < copy_h / 2u; r++) {
        memcpy(
            dst_uv + (size_t)r * dst_pitch,
            src_uv + (size_t)(uy / 2u + r) * f.stride_uv + uv_x_bytes,
            row_bytes);
    }
    if (sync_rc == 0) {
        (void)dmabuf_sync(dmabuf_fd, DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ);
    }
    munmap(src, map_len);
    close(dmabuf_fd);
    return VA_STATUS_SUCCESS;
}

VAStatus asl_vaPutImage(
    VADriverContextP ctx,
    VASurfaceID s,
    VAImageID i,
    int sx, int sy, unsigned int sw, unsigned int sh,
    int dx, int dy, unsigned int dw, unsigned int dh
) {
    (void)ctx; (void)s; (void)i;
    (void)sx; (void)sy; (void)sw; (void)sh;
    (void)dx; (void)dy; (void)dw; (void)dh;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaSetImagePalette(VADriverContextP ctx, VAImageID image, unsigned char *palette) {
    (void)ctx; (void)image; (void)palette;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaQuerySurfaceError(
    VADriverContextP ctx, VASurfaceID surface, VAStatus error_status, void **error_info
) {
    (void)ctx; (void)surface; (void)error_status;
    if (error_info) {
        *error_info = NULL;
    }
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaPutSurface(
    VADriverContextP ctx, VASurfaceID surface, void *draw,
    short sx, short sy, unsigned short sw, unsigned short sh,
    short dx, short dy, unsigned short dw, unsigned short dh,
    VARectangle *cliprects, unsigned int num_cliprects, unsigned int flags
) {
    (void)ctx; (void)surface; (void)draw;
    (void)sx; (void)sy; (void)sw; (void)sh;
    (void)dx; (void)dy; (void)dw; (void)dh;
    (void)cliprects; (void)num_cliprects; (void)flags;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaCreateSubpicture(VADriverContextP ctx, VAImageID image, VASubpictureID *subpicture) {
    (void)ctx; (void)image; (void)subpicture;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaDestroySubpicture(VADriverContextP ctx, VASubpictureID subpicture) {
    (void)ctx; (void)subpicture;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaSetSubpictureImage(VADriverContextP ctx, VASubpictureID subpicture, VAImageID image) {
    (void)ctx; (void)subpicture; (void)image;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaSetSubpictureChromakey(
    VADriverContextP ctx, VASubpictureID subpicture,
    unsigned int cmin, unsigned int cmax, unsigned int cmask
) {
    (void)ctx; (void)subpicture; (void)cmin; (void)cmax; (void)cmask;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaSetSubpictureGlobalAlpha(
    VADriverContextP ctx, VASubpictureID subpicture, float global_alpha
) {
    (void)ctx; (void)subpicture; (void)global_alpha;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaAssociateSubpicture(
    VADriverContextP ctx, VASubpictureID subpicture, VASurfaceID *targets, int num_targets,
    short sx, short sy, unsigned short sw, unsigned short sh,
    short dx, short dy, unsigned short dw, unsigned short dh, unsigned int flags
) {
    (void)ctx; (void)subpicture; (void)targets; (void)num_targets;
    (void)sx; (void)sy; (void)sw; (void)sh;
    (void)dx; (void)dy; (void)dw; (void)dh; (void)flags;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}

VAStatus asl_vaDeassociateSubpicture(
    VADriverContextP ctx, VASubpictureID subpicture, VASurfaceID *targets, int num_targets
) {
    (void)ctx; (void)subpicture; (void)targets; (void)num_targets;
    return VA_STATUS_ERROR_UNIMPLEMENTED;
}
