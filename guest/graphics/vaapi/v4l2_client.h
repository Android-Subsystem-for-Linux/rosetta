/* V4L2 M2M stateful decoder client wrapper over /dev/video0 for asl_drv_video.so. */
#ifndef ASL_VAAPI_V4L2_CLIENT_H
#define ASL_VAAPI_V4L2_CLIENT_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#define ASL_V4L2_MAX_OUT_BUFS 6
#define ASL_V4L2_MAX_CAP_BUFS 32

typedef struct {
    bool has_h264;
    bool has_hevc;
    bool has_vp8;
    bool has_vp9;
    bool has_av1;
    bool has_p010;
    uint32_t max_w_h264, max_h_h264;
    uint32_t max_w_hevc, max_h_hevc;
    uint32_t max_w_vp8, max_h_vp8;
    uint32_t max_w_vp9, max_h_vp9;
    uint32_t max_w_av1, max_h_av1;
} asl_v4l2_caps;

typedef struct {
    void *ptr;
    uint32_t length;
    bool in_use;
} asl_v4l2_out_buf;

typedef struct {
    uint32_t cap_index;
    int64_t pts_us;
    uint32_t width;
    uint32_t height;
    uint32_t stride_y;
    uint32_t stride_uv;
    uint32_t uv_offset;
    uint32_t sizeimage;
    uint32_t crop_w;
    uint32_t crop_h;
    uint32_t fourcc;
} asl_v4l2_frame;

typedef struct {
    int fd;
    bool started;
    bool draining;
    uint32_t out_fourcc;
    uint32_t cap_fourcc;
    uint32_t cap_width;
    uint32_t cap_height;
    uint32_t cap_stride_y;
    uint32_t cap_sizeimage;
    uint32_t crop_w;
    uint32_t crop_h;
    uint32_t out_count;
    uint32_t cap_count;
    asl_v4l2_out_buf out_bufs[ASL_V4L2_MAX_OUT_BUFS];
} asl_v4l2_decoder;

bool asl_v4l2_probe_caps(asl_v4l2_caps *out_caps);

int asl_v4l2_open(
    asl_v4l2_decoder *dec,
    uint32_t out_fourcc,
    uint32_t cap_fourcc,
    uint32_t width,
    uint32_t height,
    uint32_t cap_slots
);

int asl_v4l2_submit_frame(
    asl_v4l2_decoder *dec,
    const uint8_t *data,
    size_t len,
    int64_t pts_us,
    bool keyframe
);

/* Returns 1 if a decoded frame was dequeued, 0 on timeout/EAGAIN, -1 on EOS/error. */
int asl_v4l2_dequeue_frame(asl_v4l2_decoder *dec, asl_v4l2_frame *out, int timeout_ms);

int asl_v4l2_requeue_capture(asl_v4l2_decoder *dec, uint32_t cap_index);

int asl_v4l2_export_capture_dmabuf(asl_v4l2_decoder *dec, uint32_t cap_index);

int asl_v4l2_drain(asl_v4l2_decoder *dec);

void asl_v4l2_close(asl_v4l2_decoder *dec);

#endif /* ASL_VAAPI_V4L2_CLIENT_H */
