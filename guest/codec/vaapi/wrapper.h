/* Thin bindgen header exposing VA-API, V4L2, dma-buf, and DRM fourcc ABIs. */
#ifndef ASL_VAAPI_WRAPPER_H
#define ASL_VAAPI_WRAPPER_H

#if __has_include(<libdrm/drm_fourcc.h>)
#include <libdrm/drm_fourcc.h>
#elif __has_include(<drm/drm_fourcc.h>)
#include <drm/drm_fourcc.h>
#endif
#include <linux/dma-buf.h>
#include <linux/videodev2.h>
#include <va/va.h>
#include <va/va_backend.h>
#include <va/va_dec_hevc.h>
#include <va/va_drmcommon.h>
#include <va/va_enc_h264.h>
#include <va/va_enc_hevc.h>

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
#ifndef DRM_FORMAT_ARGB8888
#define DRM_FORMAT_ARGB8888 0x34325241u
#endif
#ifndef DRM_FORMAT_XRGB8888
#define DRM_FORMAT_XRGB8888 0x34325258u
#endif
#ifndef DRM_FORMAT_ABGR8888
#define DRM_FORMAT_ABGR8888 0x34324241u
#endif
#ifndef DRM_FORMAT_XBGR8888
#define DRM_FORMAT_XBGR8888 0x34324258u
#endif
#ifndef DRM_FORMAT_BGRA8888
#define DRM_FORMAT_BGRA8888 0x34324142u
#endif
#ifndef DRM_FORMAT_BGRX8888
#define DRM_FORMAT_BGRX8888 0x34325842u
#endif

#ifndef V4L2_PIX_FMT_AV1
#define V4L2_PIX_FMT_AV1 v4l2_fourcc('A', 'V', '0', '1')
#endif
#ifndef V4L2_PIX_FMT_P010
#define V4L2_PIX_FMT_P010 v4l2_fourcc('P', '0', '1', '0')
#endif

static const unsigned long ASL_VIDIOC_QUERYCAP = VIDIOC_QUERYCAP;
static const unsigned long ASL_VIDIOC_ENUM_FMT = VIDIOC_ENUM_FMT;
static const unsigned long ASL_VIDIOC_G_FMT = VIDIOC_G_FMT;
static const unsigned long ASL_VIDIOC_S_FMT = VIDIOC_S_FMT;
static const unsigned long ASL_VIDIOC_REQBUFS = VIDIOC_REQBUFS;
static const unsigned long ASL_VIDIOC_QUERYBUF = VIDIOC_QUERYBUF;
static const unsigned long ASL_VIDIOC_QBUF = VIDIOC_QBUF;
static const unsigned long ASL_VIDIOC_DQBUF = VIDIOC_DQBUF;
static const unsigned long ASL_VIDIOC_STREAMON = VIDIOC_STREAMON;
static const unsigned long ASL_VIDIOC_STREAMOFF = VIDIOC_STREAMOFF;
static const unsigned long ASL_VIDIOC_EXPBUF = VIDIOC_EXPBUF;
static const unsigned long ASL_VIDIOC_G_PARM = VIDIOC_G_PARM;
static const unsigned long ASL_VIDIOC_S_PARM = VIDIOC_S_PARM;
static const unsigned long ASL_VIDIOC_S_EXT_CTRLS = VIDIOC_S_EXT_CTRLS;
static const unsigned long ASL_VIDIOC_G_SELECTION = VIDIOC_G_SELECTION;
static const unsigned long ASL_VIDIOC_SUBSCRIBE_EVENT = VIDIOC_SUBSCRIBE_EVENT;
static const unsigned long ASL_VIDIOC_DQEVENT = VIDIOC_DQEVENT;
static const unsigned long ASL_VIDIOC_DECODER_CMD = VIDIOC_DECODER_CMD;
static const unsigned long ASL_VIDIOC_ENCODER_CMD = VIDIOC_ENCODER_CMD;
static const unsigned long ASL_VIDIOC_ENUM_FRAMESIZES = VIDIOC_ENUM_FRAMESIZES;
static const unsigned long ASL_DMA_BUF_IOCTL_SYNC = DMA_BUF_IOCTL_SYNC;

static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_BITRATE = V4L2_CID_MPEG_VIDEO_BITRATE;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_BITRATE_MODE = V4L2_CID_MPEG_VIDEO_BITRATE_MODE;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_GOP_SIZE = V4L2_CID_MPEG_VIDEO_GOP_SIZE;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_FORCE_KEY_FRAME = V4L2_CID_MPEG_VIDEO_FORCE_KEY_FRAME;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_PREPEND_SPSPPS_TO_IDR =
    V4L2_CID_MPEG_VIDEO_PREPEND_SPSPPS_TO_IDR;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_H264_PROFILE = V4L2_CID_MPEG_VIDEO_H264_PROFILE;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_H264_LEVEL = V4L2_CID_MPEG_VIDEO_H264_LEVEL;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_HEVC_PROFILE = V4L2_CID_MPEG_VIDEO_HEVC_PROFILE;
static const uint32_t ASL_V4L2_CID_MPEG_VIDEO_HEVC_LEVEL = V4L2_CID_MPEG_VIDEO_HEVC_LEVEL;

static const uint32_t ASL_V4L2_PIX_FMT_H264 = V4L2_PIX_FMT_H264;
static const uint32_t ASL_V4L2_PIX_FMT_HEVC = V4L2_PIX_FMT_HEVC;
static const uint32_t ASL_V4L2_PIX_FMT_VP8 = V4L2_PIX_FMT_VP8;
static const uint32_t ASL_V4L2_PIX_FMT_VP9 = V4L2_PIX_FMT_VP9;
static const uint32_t ASL_V4L2_PIX_FMT_AV1 = V4L2_PIX_FMT_AV1;
static const uint32_t ASL_V4L2_PIX_FMT_NV12 = V4L2_PIX_FMT_NV12;
static const uint32_t ASL_V4L2_PIX_FMT_NV12M = V4L2_PIX_FMT_NV12M;
static const uint32_t ASL_V4L2_PIX_FMT_P010 = V4L2_PIX_FMT_P010;
static const uint32_t ASL_V4L2_PIX_FMT_ABGR32 = V4L2_PIX_FMT_ABGR32;
static const uint32_t ASL_V4L2_PIX_FMT_XBGR32 = V4L2_PIX_FMT_XBGR32;
static const uint32_t ASL_V4L2_PIX_FMT_ARGB32 = V4L2_PIX_FMT_ARGB32;
static const uint32_t ASL_V4L2_PIX_FMT_XRGB32 = V4L2_PIX_FMT_XRGB32;
static const uint32_t ASL_V4L2_PIX_FMT_RGBA32 = V4L2_PIX_FMT_RGBA32;
static const uint32_t ASL_V4L2_PIX_FMT_RGBX32 = V4L2_PIX_FMT_RGBX32;

static const uint32_t ASL_DRM_FORMAT_R8 = DRM_FORMAT_R8;
static const uint32_t ASL_DRM_FORMAT_GR88 = DRM_FORMAT_GR88;
static const uint32_t ASL_DRM_FORMAT_R16 = DRM_FORMAT_R16;
static const uint32_t ASL_DRM_FORMAT_GR1616 = DRM_FORMAT_GR1616;
static const uint32_t ASL_DRM_FORMAT_NV12 = DRM_FORMAT_NV12;
static const uint32_t ASL_DRM_FORMAT_P010 = DRM_FORMAT_P010;
static const uint32_t ASL_DRM_FORMAT_ARGB8888 = DRM_FORMAT_ARGB8888;
static const uint32_t ASL_DRM_FORMAT_XRGB8888 = DRM_FORMAT_XRGB8888;
static const uint32_t ASL_DRM_FORMAT_ABGR8888 = DRM_FORMAT_ABGR8888;
static const uint32_t ASL_DRM_FORMAT_XBGR8888 = DRM_FORMAT_XBGR8888;
static const uint32_t ASL_DRM_FORMAT_BGRA8888 = DRM_FORMAT_BGRA8888;
static const uint32_t ASL_DRM_FORMAT_BGRX8888 = DRM_FORMAT_BGRX8888;

#endif /* ASL_VAAPI_WRAPPER_H */
