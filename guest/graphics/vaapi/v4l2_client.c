/* V4L2 M2M stateful decoder client wrapper over /dev/video0. */
#include "v4l2_client.h"

#include <errno.h>
#include <fcntl.h>
#include <time.h>
#include <linux/videodev2.h>
#include <poll.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <unistd.h>

#ifndef V4L2_PIX_FMT_AV1
#define V4L2_PIX_FMT_AV1 v4l2_fourcc('A', 'V', '0', '1')
#endif
#ifndef V4L2_PIX_FMT_P010
#define V4L2_PIX_FMT_P010 v4l2_fourcc('P', '0', '1', '0')
#endif

static int xioctl(int fd, unsigned long req, void *arg) {
    int rc;
    do {
        rc = ioctl(fd, req, arg);
    } while (rc < 0 && errno == EINTR);
    return rc;
}

static void query_max_size(int fd, uint32_t fourcc, uint32_t *out_w, uint32_t *out_h) {
    struct v4l2_frmsizeenum fs;
    memset(&fs, 0, sizeof(fs));
    fs.index = 0;
    fs.pixel_format = fourcc;
    if (xioctl(fd, VIDIOC_ENUM_FRAMESIZES, &fs) == 0 && fs.type == V4L2_FRMSIZE_TYPE_STEPWISE) {
        *out_w = fs.stepwise.max_width;
        *out_h = fs.stepwise.max_height;
    } else {
        *out_w = 3840;
        *out_h = 2160;
    }
}

bool asl_v4l2_probe_caps(asl_v4l2_caps *out) {
    memset(out, 0, sizeof(*out));
    int fd = open("/dev/video0", O_RDWR | O_NONBLOCK | O_CLOEXEC);
    if (fd < 0) {
        return false;
    }
    struct v4l2_capability cap;
    memset(&cap, 0, sizeof(cap));
    if (xioctl(fd, VIDIOC_QUERYCAP, &cap) < 0) {
        close(fd);
        return false;
    }
    uint32_t dev_caps = (cap.capabilities & V4L2_CAP_DEVICE_CAPS) ? cap.device_caps : cap.capabilities;
    if (!(dev_caps & V4L2_CAP_VIDEO_M2M_MPLANE) || !(dev_caps & V4L2_CAP_STREAMING)) {
        close(fd);
        return false;
    }

    for (uint32_t i = 0; i < 32; i++) {
        struct v4l2_fmtdesc fm;
        memset(&fm, 0, sizeof(fm));
        fm.index = i;
        fm.type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        if (xioctl(fd, VIDIOC_ENUM_FMT, &fm) < 0) {
            break;
        }
        switch (fm.pixelformat) {
            case V4L2_PIX_FMT_H264:
                out->has_h264 = true;
                query_max_size(fd, fm.pixelformat, &out->max_w_h264, &out->max_h_h264);
                break;
            case V4L2_PIX_FMT_HEVC:
                out->has_hevc = true;
                query_max_size(fd, fm.pixelformat, &out->max_w_hevc, &out->max_h_hevc);
                break;
            case V4L2_PIX_FMT_VP8:
                out->has_vp8 = true;
                query_max_size(fd, fm.pixelformat, &out->max_w_vp8, &out->max_h_vp8);
                break;
            case V4L2_PIX_FMT_VP9:
                out->has_vp9 = true;
                query_max_size(fd, fm.pixelformat, &out->max_w_vp9, &out->max_h_vp9);
                break;
            case V4L2_PIX_FMT_AV1:
                out->has_av1 = true;
                query_max_size(fd, fm.pixelformat, &out->max_w_av1, &out->max_h_av1);
                break;
            default:
                break;
        }
    }

    for (uint32_t i = 0; i < 16; i++) {
        struct v4l2_fmtdesc fm;
        memset(&fm, 0, sizeof(fm));
        fm.index = i;
        fm.type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        if (xioctl(fd, VIDIOC_ENUM_FMT, &fm) < 0) {
            break;
        }
        if (fm.pixelformat == V4L2_PIX_FMT_P010) {
            out->has_p010 = true;
        }
    }

    close(fd);
    return out->has_h264 || out->has_hevc || out->has_vp8 || out->has_vp9 || out->has_av1;
}

static void refresh_capture_geometry(asl_v4l2_decoder *dec) {
    struct v4l2_format fmt;
    memset(&fmt, 0, sizeof(fmt));
    fmt.type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    if (xioctl(dec->fd, VIDIOC_G_FMT, &fmt) == 0) {
        dec->cap_width = fmt.fmt.pix_mp.width;
        dec->cap_height = fmt.fmt.pix_mp.height;
        dec->cap_fourcc = fmt.fmt.pix_mp.pixelformat;
        dec->cap_stride_y = fmt.fmt.pix_mp.plane_fmt[0].bytesperline;
        dec->cap_sizeimage = fmt.fmt.pix_mp.plane_fmt[0].sizeimage;
        if (dec->cap_stride_y == 0) {
            dec->cap_stride_y = dec->cap_width;
        }
    }
    struct v4l2_selection sel;
    memset(&sel, 0, sizeof(sel));
    sel.type = V4L2_BUF_TYPE_VIDEO_CAPTURE;
    sel.target = V4L2_SEL_TGT_COMPOSE;
    if (xioctl(dec->fd, VIDIOC_G_SELECTION, &sel) == 0 && sel.r.width > 0 && sel.r.height > 0) {
        dec->crop_w = sel.r.width;
        dec->crop_h = sel.r.height;
    } else {
        dec->crop_w = dec->cap_width;
        dec->crop_h = dec->cap_height;
    }
}

static void drain_events(asl_v4l2_decoder *dec) {
    struct v4l2_event ev;
    while (xioctl(dec->fd, VIDIOC_DQEVENT, &ev) == 0) {
        if (ev.type == V4L2_EVENT_SOURCE_CHANGE) {
            refresh_capture_geometry(dec);
        }
    }
}

static void reclaim_done_outputs(asl_v4l2_decoder *dec) {
    for (;;) {
        struct v4l2_plane pl;
        struct v4l2_buffer buf;
        memset(&pl, 0, sizeof(pl));
        memset(&buf, 0, sizeof(buf));
        buf.type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        buf.memory = V4L2_MEMORY_MMAP;
        buf.length = 1;
        buf.m.planes = &pl;
        if (xioctl(dec->fd, VIDIOC_DQBUF, &buf) < 0) {
            break;
        }
        if (buf.index < dec->out_count) {
            dec->out_bufs[buf.index].in_use = false;
        }
    }
}

int asl_v4l2_open(
    asl_v4l2_decoder *dec,
    uint32_t out_fourcc,
    uint32_t cap_fourcc,
    uint32_t width,
    uint32_t height,
    uint32_t cap_slots
) {
    memset(dec, 0, sizeof(*dec));
    dec->fd = open("/dev/video0", O_RDWR | O_NONBLOCK | O_CLOEXEC);
    if (dec->fd < 0) {
        return -errno;
    }

    struct v4l2_event_subscription sub;
    memset(&sub, 0, sizeof(sub));
    sub.type = V4L2_EVENT_SOURCE_CHANGE;
    (void)xioctl(dec->fd, VIDIOC_SUBSCRIBE_EVENT, &sub);

    struct v4l2_format ofmt;
    memset(&ofmt, 0, sizeof(ofmt));
    ofmt.type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
    ofmt.fmt.pix_mp.width = width;
    ofmt.fmt.pix_mp.height = height;
    ofmt.fmt.pix_mp.pixelformat = out_fourcc;
    ofmt.fmt.pix_mp.num_planes = 1;
    ofmt.fmt.pix_mp.plane_fmt[0].sizeimage = 2u * 1024u * 1024u;
    if (xioctl(dec->fd, VIDIOC_S_FMT, &ofmt) < 0) {
        int err = -errno;
        asl_v4l2_close(dec);
        return err;
    }
    dec->out_fourcc = ofmt.fmt.pix_mp.pixelformat;

    struct v4l2_format cfmt;
    memset(&cfmt, 0, sizeof(cfmt));
    cfmt.type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    cfmt.fmt.pix_mp.width = width;
    cfmt.fmt.pix_mp.height = height;
    cfmt.fmt.pix_mp.pixelformat = cap_fourcc;
    cfmt.fmt.pix_mp.num_planes = 1;
    if (xioctl(dec->fd, VIDIOC_S_FMT, &cfmt) < 0) {
        int err = -errno;
        asl_v4l2_close(dec);
        return err;
    }
    refresh_capture_geometry(dec);

    struct v4l2_requestbuffers req;
    memset(&req, 0, sizeof(req));
    req.count = ASL_V4L2_MAX_OUT_BUFS;
    req.type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
    req.memory = V4L2_MEMORY_MMAP;
    if (xioctl(dec->fd, VIDIOC_REQBUFS, &req) < 0 || req.count == 0) {
        int err = errno ? -errno : -ENOMEM;
        asl_v4l2_close(dec);
        return err;
    }
    dec->out_count = req.count > ASL_V4L2_MAX_OUT_BUFS ? ASL_V4L2_MAX_OUT_BUFS : req.count;
    for (uint32_t i = 0; i < dec->out_count; i++) {
        struct v4l2_plane pl;
        struct v4l2_buffer q;
        memset(&pl, 0, sizeof(pl));
        memset(&q, 0, sizeof(q));
        q.type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        q.memory = V4L2_MEMORY_MMAP;
        q.index = i;
        q.length = 1;
        q.m.planes = &pl;
        if (xioctl(dec->fd, VIDIOC_QUERYBUF, &q) < 0) {
            int err = -errno;
            asl_v4l2_close(dec);
            return err;
        }
        void *p = mmap(NULL, pl.length, PROT_READ | PROT_WRITE, MAP_SHARED, dec->fd, pl.m.mem_offset);
        if (p == MAP_FAILED) {
            int err = -errno;
            asl_v4l2_close(dec);
            return err;
        }
        dec->out_bufs[i].ptr = p;
        dec->out_bufs[i].length = pl.length;
        dec->out_bufs[i].in_use = false;
    }

    if (cap_slots < 8) {
        cap_slots = 8;
    }
    if (cap_slots > ASL_V4L2_MAX_CAP_BUFS) {
        cap_slots = ASL_V4L2_MAX_CAP_BUFS;
    }
    memset(&req, 0, sizeof(req));
    req.count = cap_slots;
    req.type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    req.memory = V4L2_MEMORY_MMAP;
    if (xioctl(dec->fd, VIDIOC_REQBUFS, &req) < 0 || req.count == 0) {
        int err = errno ? -errno : -ENOMEM;
        asl_v4l2_close(dec);
        return err;
    }
    dec->cap_count = req.count;

    /* Queue all CAPTURE slots without mmap() so the host stays on zero-copy AHB path. */
    for (uint32_t i = 0; i < dec->cap_count; i++) {
        if (asl_v4l2_requeue_capture(dec, i) < 0) {
            asl_v4l2_close(dec);
            return -EIO;
        }
    }

    uint32_t out_type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
    uint32_t cap_type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    if (xioctl(dec->fd, VIDIOC_STREAMON, &out_type) < 0 ||
        xioctl(dec->fd, VIDIOC_STREAMON, &cap_type) < 0) {
        int err = -errno;
        asl_v4l2_close(dec);
        return err;
    }
    dec->started = true;
    return 0;
}

int asl_v4l2_submit_frame(
    asl_v4l2_decoder *dec,
    const uint8_t *data,
    size_t len,
    int64_t pts_us,
    bool keyframe
) {
    if (!dec->started) {
        return -EINVAL;
    }
    if (dec->draining) {
        struct v4l2_decoder_cmd cmd;
        memset(&cmd, 0, sizeof(cmd));
        cmd.cmd = V4L2_DEC_CMD_START;
        (void)xioctl(dec->fd, VIDIOC_DECODER_CMD, &cmd);
        dec->draining = false;
    }

    int slot = -1;
    for (int attempt = 0; attempt < 200; attempt++) {
        reclaim_done_outputs(dec);
        for (uint32_t i = 0; i < dec->out_count; i++) {
            if (!dec->out_bufs[i].in_use) {
                slot = (int)i;
                break;
            }
        }
        if (slot >= 0) {
            break;
        }
        struct pollfd pfd = {.fd = dec->fd, .events = POLLOUT | POLLPRI};
        (void)poll(&pfd, 1, 10);
        if (pfd.revents & POLLPRI) {
            drain_events(dec);
        }
    }
    if (slot < 0) {
        return -EAGAIN;
    }
    if (len > dec->out_bufs[slot].length) {
        return -EMSGSIZE;
    }

    memcpy(dec->out_bufs[slot].ptr, data, len);
    struct v4l2_plane pl;
    struct v4l2_buffer buf;
    memset(&pl, 0, sizeof(pl));
    memset(&buf, 0, sizeof(buf));
    pl.bytesused = (uint32_t)len;
    pl.length = dec->out_bufs[slot].length;
    buf.index = (uint32_t)slot;
    buf.type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
    buf.memory = V4L2_MEMORY_MMAP;
    buf.length = 1;
    buf.m.planes = &pl;
    buf.timestamp.tv_sec = pts_us / 1000000;
    buf.timestamp.tv_usec = pts_us % 1000000;
    if (buf.timestamp.tv_usec < 0) {
        buf.timestamp.tv_sec--;
        buf.timestamp.tv_usec += 1000000;
    }
    if (keyframe) {
        buf.flags |= V4L2_BUF_FLAG_KEYFRAME;
    }
    if (xioctl(dec->fd, VIDIOC_QBUF, &buf) < 0) {
        return -errno;
    }
    dec->out_bufs[slot].in_use = true;
    return 0;
}

int asl_v4l2_dequeue_frame(asl_v4l2_decoder *dec, asl_v4l2_frame *out, int timeout_ms) {
    if (!dec->started) {
        return -EINVAL;
    }
    drain_events(dec);
    reclaim_done_outputs(dec);

    struct v4l2_plane pl;
    struct v4l2_buffer buf;
    for (;;) {
        memset(&pl, 0, sizeof(pl));
        memset(&buf, 0, sizeof(buf));
        buf.type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        buf.memory = V4L2_MEMORY_MMAP;
        buf.length = 1;
        buf.m.planes = &pl;
        if (xioctl(dec->fd, VIDIOC_DQBUF, &buf) == 0) {
            if (pl.bytesused == 0 && (buf.flags & V4L2_BUF_FLAG_LAST)) {
                (void)asl_v4l2_requeue_capture(dec, buf.index);
                return -1;
            }
            refresh_capture_geometry(dec);
            out->cap_index = buf.index;
            out->pts_us = (int64_t)buf.timestamp.tv_sec * 1000000 + (int64_t)buf.timestamp.tv_usec;
            out->width = dec->cap_width;
            out->height = dec->cap_height;
            out->stride_y = dec->cap_stride_y;
            out->stride_uv = dec->cap_stride_y;
            out->uv_offset = dec->cap_stride_y * dec->cap_height;
            out->sizeimage = dec->cap_sizeimage;
            out->crop_w = dec->crop_w;
            out->crop_h = dec->crop_h;
            out->fourcc = dec->cap_fourcc;
            return 1;
        }
        if (errno == EPIPE) {
            return -1;
        }
        if (errno != EAGAIN || timeout_ms == 0) {
            return (errno == EAGAIN) ? 0 : -1;
        }
        struct pollfd pfd = {.fd = dec->fd, .events = POLLIN | POLLPRI};
        int pr = poll(&pfd, 1, timeout_ms);
        if (pr <= 0) {
            return 0;
        }
        if (pfd.revents & POLLPRI) {
            drain_events(dec);
        }
        if (pfd.revents & POLLERR) {
            return -1;
        }
        timeout_ms = 0; /* Try non-blocking DQBUF once more after poll wakeup. */
    }
}

int asl_v4l2_requeue_capture(asl_v4l2_decoder *dec, uint32_t cap_index) {
    struct v4l2_plane pl;
    struct v4l2_buffer buf;
    memset(&pl, 0, sizeof(pl));
    memset(&buf, 0, sizeof(buf));
    buf.index = cap_index;
    buf.type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    buf.memory = V4L2_MEMORY_MMAP;
    buf.length = 1;
    buf.m.planes = &pl;
    return xioctl(dec->fd, VIDIOC_QBUF, &buf) < 0 ? -errno : 0;
}

int asl_v4l2_export_capture_dmabuf(asl_v4l2_decoder *dec, uint32_t cap_index) {
    struct v4l2_exportbuffer exp;
    memset(&exp, 0, sizeof(exp));
    exp.type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
    exp.index = cap_index;
    exp.plane = 0;
    exp.flags = O_CLOEXEC | O_RDONLY;
    if (xioctl(dec->fd, VIDIOC_EXPBUF, &exp) < 0) {
        return -errno;
    }
    return exp.fd;
}

int asl_v4l2_drain(asl_v4l2_decoder *dec) {
    if (!dec->started || dec->draining) {
        return 0;
    }
    struct v4l2_decoder_cmd cmd;
    memset(&cmd, 0, sizeof(cmd));
    cmd.cmd = V4L2_DEC_CMD_STOP;
    if (xioctl(dec->fd, VIDIOC_DECODER_CMD, &cmd) < 0) {
        return -errno;
    }
    dec->draining = true;
    return 0;
}

void asl_v4l2_close(asl_v4l2_decoder *dec) {
    if (dec->fd >= 0 && dec->started) {
        uint32_t out_type = V4L2_BUF_TYPE_VIDEO_OUTPUT_MPLANE;
        uint32_t cap_type = V4L2_BUF_TYPE_VIDEO_CAPTURE_MPLANE;
        (void)xioctl(dec->fd, VIDIOC_STREAMOFF, &out_type);
        (void)xioctl(dec->fd, VIDIOC_STREAMOFF, &cap_type);
    }
    for (uint32_t i = 0; i < dec->out_count; i++) {
        if (dec->out_bufs[i].ptr && dec->out_bufs[i].ptr != MAP_FAILED) {
            munmap(dec->out_bufs[i].ptr, dec->out_bufs[i].length);
        }
        dec->out_bufs[i].ptr = NULL;
    }
    if (dec->fd >= 0) {
        close(dec->fd);
        dec->fd = -1;
    }
    dec->started = false;
}
