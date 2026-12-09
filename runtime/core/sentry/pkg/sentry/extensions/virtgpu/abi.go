//go:build linux || android

// Package virtgpu implements a virtual Linux DRM virtio-gpu render node
// (/dev/dri/renderD128) in gVisor Sentry that bridges standard DRM, virtio-gpu,
// PRIME dma-buf, and sync_file ioctls to the host Kumquat GPU server.
package virtgpu

import (
	"encoding/binary"
	"math"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	// CharMajor and RenderMinor identify /dev/dri/renderD128 per Linux DRM ABI.
	CharMajor   = 226
	RenderMinor = 128

	// Linux ioctl bitfield constants (arm64/x86_64 generic).
	iocNRMask    = 0xff
	iocTypeMask  = 0xff
	iocSizeMask  = 0x3fff
	iocTypeShift = 8
	iocSizeShift = 16

	drmIoctlBase   = 'd'
	drmCommandBase = 0x40

	// Core DRM ioctl numbers (_IOC_NR).
	drmNRVersion               = 0x00
	drmNRGemClose              = 0x09
	drmNRGetCap                = 0x0c
	drmNRPrimeHandleToFD       = 0x2d
	drmNRPrimeFDToHandle       = 0x2e
	drmNRSyncobjCreate         = 0xbf
	drmNRSyncobjDestroy        = 0xc0
	drmNRSyncobjHandleToFD     = 0xc1
	drmNRSyncobjFDToHandle     = 0xc2
	drmNRSyncobjWait           = 0xc3
	drmNRSyncobjReset          = 0xc4
	drmNRSyncobjSignal         = 0xc5
	drmNRSyncobjTimelineWait   = 0xca
	drmNRSyncobjQuery          = 0xcb
	drmNRSyncobjTransfer       = 0xcc
	drmNRSyncobjTimelineSignal = 0xcd
	drmNRSyncobjEventfd        = 0xcf

	// virtio-gpu driver ioctl numbers (_IOC_NR).
	drmNRVirtgpuMap                = drmCommandBase + 0x01
	drmNRVirtgpuExecbuffer         = drmCommandBase + 0x02
	drmNRVirtgpuGetParam           = drmCommandBase + 0x03
	drmNRVirtgpuResourceCreate     = drmCommandBase + 0x04
	drmNRVirtgpuResourceInfo       = drmCommandBase + 0x05
	drmNRVirtgpuTransferFromHost   = drmCommandBase + 0x06
	drmNRVirtgpuTransferToHost     = drmCommandBase + 0x07
	drmNRVirtgpuWait               = drmCommandBase + 0x08
	drmNRVirtgpuGetCaps            = drmCommandBase + 0x09
	drmNRVirtgpuResourceCreateBlob = drmCommandBase + 0x0a
	drmNRVirtgpuContextInit        = drmCommandBase + 0x0b

	// DRM_IOCTL_GET_CAP capabilities.
	drmCapDumbBuffer         = 0x1
	drmCapPrime              = 0x5
	drmCapTimestampMonotonic = 0x6
	drmCapSyncobj            = 0x13
	drmCapSyncobjTimeline    = 0x14
	drmPrimeCapImport        = 0x1
	drmPrimeCapExport        = 0x2

	// DRM syncobj flags.
	drmSyncobjCreateSignaled           = 1 << 0
	drmSyncobjFDToHandleImportSyncFile = 1 << 0
	drmSyncobjHandleToFDExportSyncFile = 1 << 0
	drmSyncobjWaitFlagsWaitAll         = 1 << 0
	drmSyncobjWaitFlagsWaitForSubmit   = 1 << 1
	drmSyncobjWaitFlagsWaitAvailable   = 1 << 2
	drmSyncobjWaitFlagsWaitDeadline    = 1 << 3
	drmSyncobjWaitFlagsValidMask       = drmSyncobjWaitFlagsWaitAll | drmSyncobjWaitFlagsWaitForSubmit | drmSyncobjWaitFlagsWaitAvailable | drmSyncobjWaitFlagsWaitDeadline
	drmSyncobjQueryFlagsLastSubmitted  = 1 << 0
	virtgpuExecbufSyncobjReset         = 1 << 0

	// DRM PRIME flags.
	drmCloexec = 0o2000000 // O_CLOEXEC
	drmRDWR    = 0x2       // O_RDWR

	// VIRTGPU_PARAM_* identifiers.
	virtgpuParam3DFeatures        = 1
	virtgpuParamCapsetQueryFix    = 2
	virtgpuParamResourceBlob      = 3
	virtgpuParamHostVisible       = 4
	virtgpuParamCrossDevice       = 5
	virtgpuParamContextInit       = 6
	virtgpuParamSupportedCapsets  = 7
	virtgpuParamExplicitDebugName = 8
	virtgpuParamCreateFencePass   = 9
	virtgpuParamCreateGuestHandle = 10

	// VIRTGPU_DRM_CAPSET_GFXSTREAM_VULKAN (checked by upstream Mesa DrmVirtGpuDevice::init).
	virtgpuCapsetGfxstreamVulkan = 3

	// VIRTGPU_CONTEXT_PARAM_* identifiers.
	virtgpuCtxParamCapsetID  = 0x0001
	virtgpuCtxParamNumRings  = 0x0002
	virtgpuCtxParamDebugName = 0x0004

	// VIRTGPU_EXECBUF_* flags.
	virtgpuExecbufFenceFDIn    = 0x01
	virtgpuExecbufFenceFDOut   = 0x02
	virtgpuExecbufRingIdx      = 0x04
	virtgpuExecbufShareableOut = 0x10

	// VIRTGPU_WAIT_NOWAIT flag.
	virtgpuWaitNoWait = 0x01

	// DMA-BUF ioctl commands.
	dmaBufIoctlSync           = 0x40086200
	dmaBufSetNameA            = 0x40046201
	dmaBufSetNameB            = 0x40086201
	dmaBufIoctlExportSyncFile = 0xc0086202
	dmaBufIoctlImportSyncFile = 0x40086203

	dmaBufSyncRead      = 1 << 0
	dmaBufSyncWrite     = 2 << 0
	dmaBufSyncRW        = dmaBufSyncRead | dmaBufSyncWrite
	dmaBufSyncEnd       = 1 << 2
	dmaBufSyncValidMask = dmaBufSyncRW | dmaBufSyncEnd

	// sync_file ioctl commands.
	syncIocMerge    = 0xc0303e03
	syncIocFileInfo = 0xc0383e04

	// Linux UAPI struct sizes (64-bit little-endian).
	sizeDrmVersion                = 64
	sizeDrmGemClose               = 8
	sizeDrmGetCap                 = 16
	sizeDrmPrimeHandle            = 12
	sizeVirtgpuMap                = 16
	sizeVirtgpuExecbuffer         = 64
	sizeVirtgpuGetParam           = 16
	sizeVirtgpuResourceCreate     = 56
	sizeVirtgpuResourceInfo       = 16
	sizeVirtgpuTransfer           = 44
	sizeVirtgpuWait               = 8
	sizeVirtgpuGetCaps            = 24
	sizeVirtgpuResourceCreateBlob = 48
	sizeVirtgpuContextInit        = 16
	sizeVirtgpuCtxSetParam        = 16
	sizeSyncMergeData             = 48
	sizeSyncFileInfo              = 56
	sizeSyncFenceInfo             = 80
	sizeDrmSyncobjCreate          = 8
	sizeDrmSyncobjDestroy         = 8
	sizeDrmSyncobjHandle          = 16
	sizeDrmSyncobjTransfer        = 32
	sizeDrmSyncobjWait            = 40
	sizeDrmSyncobjTimelineWait    = 48
	sizeDrmSyncobjArray           = 16
	sizeDrmSyncobjTimelineArray   = 24
	sizeDrmSyncobjEventfd         = 24
	sizeVirtgpuExecbufSyncobj     = 16

	// Kumquat wire protocol constants (matching magma-gpu 0.1.85).
	kumquatCmdGetNumCapsets      = 0x101
	kumquatCmdGetCapsetInfo      = 0x102
	kumquatCmdGetCapset          = 0x103
	kumquatCmdResourceCreateBlob = 0x104
	kumquatCmdCtxCreate          = 0x200
	kumquatCmdCtxDestroy         = 0x201
	kumquatCmdCtxAttachRes       = 0x202
	kumquatCmdCtxDetachRes       = 0x203
	kumquatCmdResourceCreate3D   = 0x204
	kumquatCmdTransferToHost     = 0x205
	kumquatCmdTransferFromHost   = 0x206
	kumquatCmdSubmit3D           = 0x207
	kumquatCmdSyncCreate         = 0x400
	kumquatCmdSyncDestroy        = 0x401
	kumquatCmdSyncSignalPoint    = 0x402
	kumquatCmdSyncExportPoint    = 0x403
	kumquatCmdQueryHostCaps      = 0x404

	kumquatRespNumCapsets      = 0x3002
	kumquatRespCapsetInfo      = 0x3003
	kumquatRespCapset          = 0x3004
	kumquatRespContextCreate   = 0x3005
	kumquatRespResourceCreate  = 0x3006
	kumquatRespCmdSubmit3D     = 0x3007
	kumquatRespSyncCreate      = 0x3400
	kumquatRespSyncExportPoint = 0x3403
	kumquatRespHostCaps        = 0x3404

	kumquatHostCapGLES        = 1 << 0
	kumquatHostCapVulkan      = 1 << 1
	kumquatHostCapZink        = 1 << 2
	kumquatHostCapVideoDecode = 1 << 3

	kumquatSyncSignalFlagReset = 1 << 0
	kumquatSyncExportSignaled  = 0
	kumquatSyncExportHasFD     = 1
	kumquatSyncExportUnavail   = 2

	kumquatHandleTypeMemDmaBuf = 0x2

	kumquatFlagFence          = 1 << 0
	kumquatFlagRingIdx        = 1 << 1
	kumquatFlagFenceShareable = 1 << 2

	kumquatMaxCommandSize = 4096
)

func iocType(cmd uint32) uint32 { return (cmd >> iocTypeShift) & iocTypeMask }
func iocNR(cmd uint32) uint32   { return cmd & iocNRMask }
func iocSize(cmd uint32) int    { return int((cmd >> iocSizeShift) & iocSizeMask) }

// copyInStruct copies min(userSize, len(dst)) bytes from addr into zeroed dst.
func copyInStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, dst []byte, userSize int) error {
	clear(dst)
	n := min(userSize, len(dst))
	if n <= 0 {
		return nil
	}
	got, err := io.CopyIn(ctx, addr, dst[:n], usermem.IOOpts{})
	if err != nil {
		return err
	}
	if got != n {
		return linuxerr.EFAULT
	}
	return nil
}

// copyOutStruct copies min(userSize, len(src)) bytes to addr.
func copyOutStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, src []byte, userSize int) error {
	n := min(userSize, len(src))
	if n <= 0 {
		return nil
	}
	put, err := io.CopyOut(ctx, addr, src[:n], usermem.IOOpts{})
	if err != nil {
		return err
	}
	if put != n {
		return linuxerr.EFAULT
	}
	return nil
}

func u32At(b []byte, off int) uint32 { return binary.LittleEndian.Uint32(b[off : off+4]) }
func u64At(b []byte, off int) uint64 { return binary.LittleEndian.Uint64(b[off : off+8]) }
func put32(b []byte, off int, v uint32) {
	binary.LittleEndian.PutUint32(b[off:off+4], v)
}
func put64(b []byte, off int, v uint64) {
	binary.LittleEndian.PutUint64(b[off:off+8], v)
}

func pageRoundUp(size uint64) (uint64, bool) {
	pageSize := uint64(hostarch.PageSize)
	if size == 0 || size > math.MaxUint64-pageSize {
		return 0, false
	}
	return (size + pageSize - 1) &^ (pageSize - 1), true
}
