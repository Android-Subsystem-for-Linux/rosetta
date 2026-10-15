// Package ntsync implements the Linux NT synchronization device outside gVisor.
package ntsync

import (
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/usermem"
)

// Linux include/uapi/linux/ntsync.h. These commands have the same layout on
// arm64 and the other Linux architectures using the generic ioctl encoding.
const (
	iocCreateSem   = 0x40084e80
	iocSemRelease  = 0xc0044e81
	iocWaitAny     = 0xc0284e82
	iocWaitAll     = 0xc0284e83
	iocCreateMutex = 0x40084e84
	iocMutexUnlock = 0xc0084e85
	iocMutexKill   = 0x40044e86
	iocCreateEvent = 0x40084e87
	iocEventSet    = 0x80044e88
	iocEventReset  = 0x80044e89
	iocEventPulse  = 0x80044e8a
	iocSemRead     = 0x80084e8b
	iocMutexRead   = 0x80084e8c
	iocEventRead   = 0x80084e8d
	waitRealtime   = 1
	maxWaitCount   = 64
)

// ioctlBuffer encodes the fixed-width Linux UAPI without generated code or
// native pointers. User-memory copies must happen outside synchronization locks.
type ioctlBuffer [40]byte

func (b *ioctlBuffer) copyIn(ctx context.Context, io usermem.IO, addr hostarch.Addr, size int) error {
	n, err := io.CopyIn(ctx, addr, b[:size], usermem.IOOpts{})
	if err == nil && n != size {
		return linuxerr.EFAULT
	}
	return err
}

func (b *ioctlBuffer) copyOut(ctx context.Context, io usermem.IO, addr hostarch.Addr, offset, size int) error {
	n, err := io.CopyOut(ctx, addr, b[offset:offset+size], usermem.IOOpts{})
	if err == nil && n != size {
		return linuxerr.EFAULT
	}
	return err
}

func (b *ioctlBuffer) uint32(offset int) uint32 {
	return hostarch.ByteOrder.Uint32(b[offset : offset+4])
}
func (b *ioctlBuffer) uint64(offset int) uint64 {
	return hostarch.ByteOrder.Uint64(b[offset : offset+8])
}
func (b *ioctlBuffer) put32(offset int, value uint32) {
	hostarch.ByteOrder.PutUint32(b[offset:offset+4], value)
}
