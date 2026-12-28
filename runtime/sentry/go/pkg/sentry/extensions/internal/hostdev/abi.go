//go:build linux || android

// Package hostdev holds shared host-bridging primitives (host FD mmap backing,
// DMA-BUF/sync_file UAPI helpers, sysfs population, and SEQPACKET SCM_RIGHTS
// transport) used by Sentry device extensions such as virtgpu and v4l2.
package hostdev

import (
	"encoding/binary"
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

// AlignUp rounds v up to a multiple of align (supports any positive align).
func AlignUp(v, align uint64) uint64 {
	if align <= 1 {
		return v
	}
	rem := v % align
	if rem == 0 {
		return v
	}
	return v + (align - rem)
}

// HostPageRoundUp rounds size up to hostarch.HostPageSize, returning false on zero or overflow.
func HostPageRoundUp(size uint64) (uint64, bool) {
	pageSize := uint64(hostarch.HostPageSize)
	if size == 0 || size > math.MaxUint64-pageSize {
		return 0, false
	}
	return (size + pageSize - 1) &^ (pageSize - 1), true
}

func U16At(b []byte, off int) uint16    { return binary.LittleEndian.Uint16(b[off : off+2]) }
func U32At(b []byte, off int) uint32    { return binary.LittleEndian.Uint32(b[off : off+4]) }
func U64At(b []byte, off int) uint64    { return binary.LittleEndian.Uint64(b[off : off+8]) }
func I64At(b []byte, off int) int64     { return int64(binary.LittleEndian.Uint64(b[off : off+8])) }
func Put16(b []byte, off int, v uint16) { binary.LittleEndian.PutUint16(b[off:off+2], v) }
func Put32(b []byte, off int, v uint32) { binary.LittleEndian.PutUint32(b[off:off+4], v) }
func Put64(b []byte, off int, v uint64) { binary.LittleEndian.PutUint64(b[off:off+8], v) }
func PutI64(b []byte, off int, v int64) { binary.LittleEndian.PutUint64(b[off:off+8], uint64(v)) }
