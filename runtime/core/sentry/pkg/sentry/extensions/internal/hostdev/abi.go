//go:build linux || android

// Package hostdev holds shared host-bridging primitives (host FD mmap backing,
// DMA-BUF/sync_file UAPI helpers, sysfs population, and SEQPACKET SCM_RIGHTS
// transport) used by Sentry device extensions such as virtgpu and v4l2.
package hostdev

import (
	"math"

	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

const (
	// Shared Linux UAPI DMA-BUF ioctl commands and sync flags.
	DmaBufIoctlSync           = 0x40086200
	DmaBufSetNameA            = 0x40046201
	DmaBufSetNameB            = 0x40086201
	DmaBufIoctlExportSyncFile = 0xc0086202
	DmaBufIoctlImportSyncFile = 0x40086203

	DmaBufSyncRead      = 1 << 0
	DmaBufSyncWrite     = 2 << 0
	DmaBufSyncRW        = DmaBufSyncRead | DmaBufSyncWrite
	DmaBufSyncEnd       = 1 << 2
	DmaBufSyncValidMask = DmaBufSyncRW | DmaBufSyncEnd

	// Shared Linux UAPI sync_file ioctl commands and struct sizes.
	SyncIocMerge      = 0xc0303e03
	SyncIocFileInfo   = 0xc0383e04
	SizeSyncFileInfo  = 56
	SizeSyncFenceInfo = 80
)

// CopyInStruct copies min(userSize, len(dst)) bytes from addr into zeroed dst.
func CopyInStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, dst []byte, userSize int) error {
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

// CopyOutStruct copies min(userSize, len(src)) bytes to addr.
func CopyOutStruct(ctx context.Context, io usermem.IO, addr hostarch.Addr, src []byte, userSize int) error {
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

// PageRoundUp rounds size up to hostarch.PageSize, returning false on zero or overflow.
func PageRoundUp(size uint64) (uint64, bool) {
	pageSize := uint64(hostarch.PageSize)
	if size == 0 || size > math.MaxUint64-pageSize {
		return 0, false
	}
	return (size + pageSize - 1) &^ (pageSize - 1), true
}
