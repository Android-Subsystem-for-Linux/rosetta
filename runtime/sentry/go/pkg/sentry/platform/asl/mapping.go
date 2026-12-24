//go:build arm64

package asl

import (
	"fmt"
	"math"
	"sync/atomic"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/arch"
)

const mappingSpinIters = 128

// futexWait sleeps on *addr while it equals expected. EINTR and EAGAIN
// normalize to 0 so callers simply re-check state in their loop.
func futexWait(addr *uint32, expected uint32, timeout *unix.Timespec) unix.Errno {
	_, _, errno := unix.Syscall6(
		unix.SYS_FUTEX,
		uintptr(unsafe.Pointer(addr)),
		linux.FUTEX_WAIT,
		uintptr(expected),
		uintptr(unsafe.Pointer(timeout)),
		0, 0,
	)
	if errno == unix.EINTR || errno == unix.EAGAIN {
		return 0
	}
	return errno
}

func futexWake(addr *uint32, count uint32) {
	_, _, _ = unix.Syscall6(
		unix.SYS_FUTEX,
		uintptr(unsafe.Pointer(addr)),
		linux.FUTEX_WAKE,
		uintptr(count),
		0, 0, 0,
	)
}

// mappingChannel serializes host-initiated mmap/munmap/mprotect/membarrier
// requests across the 2-page MappingRequest (RO) + MappingReply (RW) channel.
// Callers must hold AddressSpace.mappingMu.
type mappingChannel struct {
	req   *hosted.MappingRequest
	reply *hosted.MappingReply
	seq   uint32
}

func (m *mappingChannel) init(req *hosted.MappingRequest, reply *hosted.MappingReply) {
	m.req = req
	m.reply = reply
	m.seq = 0
	atomic.StoreUint32(&req.ReqSeq, 0)
	atomic.StoreUint32(&reply.AckSeq, 0)
}

func (m *mappingChannel) markDead() {
	if m.reply == nil {
		return
	}
	atomic.OrUint32(&m.reply.AckSeq, hosted.MappingDeadBit)
	futexWake(&m.reply.AckSeq, math.MaxInt32)
}

func (m *mappingChannel) call(dead *atomic.Bool, sysno uintptr, args ...arch.SyscallArgument) (uintptr, error) {
	if dead.Load() {
		return 0, errDeadSubprocess
	}
	m.req.Sysno = uint64(sysno)
	clear(m.req.Args[:])
	for i := 0; i < len(args) && i < len(m.req.Args); i++ {
		m.req.Args[i] = args[i].Uint64()
	}

	nextSeq := (m.seq % hosted.MappingSeqMask) + 1
	m.seq = nextSeq
	atomic.StoreUint32(&m.req.ReqSeq, nextSeq)
	futexWake(&m.req.ReqSeq, 1)

	if err := m.waitReply(dead, nextSeq); err != nil {
		return 0, err
	}
	ret := int64(m.reply.Ret)
	if ret < 0 {
		return 0, unix.Errno(-ret)
	}
	return uintptr(ret), nil
}

func (m *mappingChannel) waitReply(dead *atomic.Bool, expectedSeq uint32) error {
	for range mappingSpinIters {
		ack := atomic.LoadUint32(&m.reply.AckSeq)
		if ack&hosted.MappingDeadBit != 0 || dead.Load() {
			return errDeadSubprocess
		}
		if ack&hosted.MappingSeqMask == expectedSeq {
			return nil
		}
		spinloop()
	}

	for {
		ack := atomic.LoadUint32(&m.reply.AckSeq)
		if ack&hosted.MappingDeadBit != 0 || dead.Load() {
			return errDeadSubprocess
		}
		if ack&hosted.MappingSeqMask == expectedSeq {
			return nil
		}
		waitVal := ack | hosted.MappingSentryWaiting
		if ack&hosted.MappingSentryWaiting == 0 {
			if !atomic.CompareAndSwapUint32(&m.reply.AckSeq, ack, waitVal) {
				continue
			}
		}
		// Re-check dead after publishing MappingSentryWaiting to close the race with markDead().
		if dead.Load() {
			return errDeadSubprocess
		}
		if errno := futexWait(&m.reply.AckSeq, waitVal, nil); errno != 0 {
			return fmt.Errorf("asl mapping futex wait: %w", errno)
		}
	}
}
