/* Bindgen wrapper exposing Linux DRM, virtio-gpu, syncobj, and dma-buf UAPI ABIs. */
#ifndef ASL_DRM_UAPI_WRAPPER_H
#define ASL_DRM_UAPI_WRAPPER_H

#include <fcntl.h>

#include "drm-uapi/dma-buf.h"
#include "drm-uapi/drm.h"
#include "drm-uapi/virtgpu_drm.h"

static const unsigned long ASL_DRM_IOCTL_VERSION = DRM_IOCTL_VERSION;
static const unsigned long ASL_DRM_IOCTL_GEM_CLOSE = DRM_IOCTL_GEM_CLOSE;
static const unsigned long ASL_DRM_IOCTL_PRIME_HANDLE_TO_FD = DRM_IOCTL_PRIME_HANDLE_TO_FD;
static const unsigned long ASL_DRM_IOCTL_PRIME_FD_TO_HANDLE = DRM_IOCTL_PRIME_FD_TO_HANDLE;

static const unsigned long ASL_DRM_IOCTL_SYNCOBJ_CREATE = DRM_IOCTL_SYNCOBJ_CREATE;
static const unsigned long ASL_DRM_IOCTL_SYNCOBJ_DESTROY = DRM_IOCTL_SYNCOBJ_DESTROY;
static const unsigned long ASL_DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD = DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD;
static const unsigned long ASL_DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE = DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE;
static const unsigned long ASL_DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT = DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT;
static const unsigned long ASL_DRM_IOCTL_SYNCOBJ_TRANSFER = DRM_IOCTL_SYNCOBJ_TRANSFER;
static const unsigned long ASL_DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL =
    DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL;

static const unsigned long ASL_DRM_IOCTL_VIRTGPU_MAP = DRM_IOCTL_VIRTGPU_MAP;
static const unsigned long ASL_DRM_IOCTL_VIRTGPU_RESOURCE_CREATE =
    DRM_IOCTL_VIRTGPU_RESOURCE_CREATE;
static const unsigned long ASL_DRM_IOCTL_VIRTGPU_RESOURCE_INFO = DRM_IOCTL_VIRTGPU_RESOURCE_INFO;
static const unsigned long ASL_DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST =
    DRM_IOCTL_VIRTGPU_TRANSFER_FROM_HOST;
static const unsigned long ASL_DRM_IOCTL_VIRTGPU_TRANSFER_TO_HOST =
    DRM_IOCTL_VIRTGPU_TRANSFER_TO_HOST;
static const unsigned long ASL_DRM_IOCTL_VIRTGPU_WAIT = DRM_IOCTL_VIRTGPU_WAIT;

static const unsigned long ASL_DMA_BUF_IOCTL_SYNC = DMA_BUF_IOCTL_SYNC;
static const unsigned long ASL_DMA_BUF_IOCTL_IMPORT_SYNC_FILE = DMA_BUF_IOCTL_IMPORT_SYNC_FILE;

#endif /* ASL_DRM_UAPI_WRAPPER_H */
