#pragma once

#include "drm-uapi/drm.h"
#include "drm-uapi/drm_fourcc.h"
#include "drm-uapi/drm_mode.h"

// Expose `_IOWR` and `fourcc_code` macro constants as typed constants for bindgen.
static const unsigned long GFXBENCH_DRM_IOCTL_MODE_GETRESOURCES = DRM_IOCTL_MODE_GETRESOURCES;
static const unsigned long GFXBENCH_DRM_IOCTL_MODE_SETCRTC = DRM_IOCTL_MODE_SETCRTC;
static const unsigned long GFXBENCH_DRM_IOCTL_MODE_GETCONNECTOR = DRM_IOCTL_MODE_GETCONNECTOR;
static const unsigned long GFXBENCH_DRM_IOCTL_MODE_RMFB = DRM_IOCTL_MODE_RMFB;
static const unsigned long GFXBENCH_DRM_IOCTL_MODE_PAGE_FLIP = DRM_IOCTL_MODE_PAGE_FLIP;
static const unsigned long GFXBENCH_DRM_IOCTL_MODE_ADDFB2 = DRM_IOCTL_MODE_ADDFB2;
static const unsigned int GFXBENCH_DRM_FORMAT_XRGB8888 = DRM_FORMAT_XRGB8888;
static const unsigned int GFXBENCH_DRM_FORMAT_ABGR8888 = DRM_FORMAT_ABGR8888;
