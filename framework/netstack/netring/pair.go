//go:build linux || android

// Package netring implements the cross-process shared-memory virtual NIC ring
// between engine and container Sentries, reusing gVisor's sharedmem/pipe ring
// buffer over one sealed memfd and two non-blocking eventfds.
package netring

import (
	"encoding/binary"
	"fmt"
	"unsafe"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/netring"
	"golang.org/x/sys/unix"
)

// RingFDs holds the three file descriptors identifying one side of a netring.
type RingFDs struct {
	MemFD     int
	TxEventFD int
	RxEventFD int
}

// PairFDs holds both sides of a freshly allocated netring. The engine owns
// Host; Peer is duplicated (via DupFDs) and handed to the container Sentry.
type PairFDs struct {
	Host RingFDs
	Peer RingFDs
}

// NewPair allocates a sealed memfd with pre-initialized sharedmem/pipe headers
// and two EFD_NONBLOCK|EFD_CLOEXEC eventfds for bidirectional wakeups.
func NewPair(ringSize uint32) (PairFDs, error) {
	if ringSize == 0 {
		ringSize = abi.DefaultRingSize
	}
	if ringSize < abi.MinRingSize || ringSize%8 != 0 {
		return PairFDs{}, fmt.Errorf("netring: invalid ring size %d (min %d, 8B aligned)", ringSize, abi.MinRingSize)
	}
	memFD, err := createSealedRingMemFD(ringSize)
	if err != nil {
		return PairFDs{}, err
	}
	s2eEventFD, err := unix.Eventfd(0, unix.EFD_NONBLOCK|unix.EFD_CLOEXEC)
	if err != nil {
		_ = unix.Close(memFD)
		return PairFDs{}, fmt.Errorf("netring: create s2e eventfd: %w", err)
	}
	e2sEventFD, err := unix.Eventfd(0, unix.EFD_NONBLOCK|unix.EFD_CLOEXEC)
	if err != nil {
		_ = unix.Close(s2eEventFD)
		_ = unix.Close(memFD)
		return PairFDs{}, fmt.Errorf("netring: create e2s eventfd: %w", err)
	}
	// Host (engine) transmits on e2s and receives on s2e.
	hostFDs := RingFDs{MemFD: memFD, TxEventFD: e2sEventFD, RxEventFD: s2eEventFD}
	// Peer (Sentry) transmits on s2e and receives on e2s; dup so both ends own
	// independent descriptor lifetimes.
	peerFDs, err := DupFDs(RingFDs{MemFD: memFD, TxEventFD: s2eEventFD, RxEventFD: e2sEventFD})
	if err != nil {
		CloseFDs(hostFDs)
		return PairFDs{}, err
	}
	return PairFDs{Host: hostFDs, Peer: peerFDs}, nil
}

func createSealedRingMemFD(ringSize uint32) (int, error) {
	fd, err := unix.MemfdCreate("asl-netring", unix.MFD_CLOEXEC|unix.MFD_ALLOW_SEALING)
	if err != nil {
		return -1, fmt.Errorf("netring: memfd_create: %w", err)
	}
	s2eOff := abi.ControlSize
	e2sOff := abi.ControlSize + ringSize
	totalSize := int64(e2sOff) + int64(ringSize)
	if err := unix.Ftruncate(fd, totalSize); err != nil {
		_ = unix.Close(fd)
		return -1, fmt.Errorf("netring: ftruncate(%d): %w", totalSize, err)
	}
	if err := initRingMemFD(fd, s2eOff, e2sOff, ringSize); err != nil {
		_ = unix.Close(fd)
		return -1, err
	}
	const seals = unix.F_SEAL_SHRINK | unix.F_SEAL_GROW | unix.F_SEAL_SEAL
	if _, err := unix.FcntlInt(uintptr(fd), unix.F_ADD_SEALS, seals); err != nil {
		_ = unix.Close(fd)
		return -1, fmt.Errorf("netring: seal memfd: %w", err)
	}
	return fd, nil
}

func initRingMemFD(fd int, s2eOff, e2sOff, ringSize uint32) error {
	hdr := abi.ControlHeader{
		Magic:     abi.Magic,
		Version:   abi.Version,
		S2EOffset: s2eOff,
		S2ESize:   ringSize,
		E2SOffset: e2sOff,
		E2SSize:   ringSize,
	}
	// SAFETY: hdr is a fixed-size plain struct of uint32/atomic.Uint32 and padding bytes.
	hdrBytes := unsafe.Slice((*byte)(unsafe.Pointer(&hdr)), unsafe.Sizeof(hdr))
	if n, err := unix.Pwrite(fd, hdrBytes, 0); err != nil || n != len(hdrBytes) {
		return fmt.Errorf("netring: write control header: n=%d err=%w", n, err)
	}
	// Pre-write sharedmem/pipe's initial slotFree sentinel at offset 0 of both
	// rings before either peer can start pulling (matches sharedmem/queuepair.go).
	var slotFree [8]byte
	binary.LittleEndian.PutUint64(slotFree[:], abi.PipeSlotFree)
	for _, off := range []int64{int64(s2eOff), int64(e2sOff)} {
		if n, err := unix.Pwrite(fd, slotFree[:], off); err != nil || n != len(slotFree) {
			return fmt.Errorf("netring: init pipe slotFree at %d: n=%d err=%w", off, n, err)
		}
	}
	return nil
}

// DupFDs duplicates all three descriptors with FD_CLOEXEC set.
func DupFDs(src RingFDs) (RingFDs, error) {
	memFD, err := unix.FcntlInt(uintptr(src.MemFD), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return RingFDs{MemFD: -1, TxEventFD: -1, RxEventFD: -1}, fmt.Errorf("netring: dup memfd %d: %w", src.MemFD, err)
	}
	txFD, err := unix.FcntlInt(uintptr(src.TxEventFD), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		_ = unix.Close(memFD)
		return RingFDs{MemFD: -1, TxEventFD: -1, RxEventFD: -1}, fmt.Errorf("netring: dup tx eventfd %d: %w", src.TxEventFD, err)
	}
	rxFD, err := unix.FcntlInt(uintptr(src.RxEventFD), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		_ = unix.Close(txFD)
		_ = unix.Close(memFD)
		return RingFDs{MemFD: -1, TxEventFD: -1, RxEventFD: -1}, fmt.Errorf("netring: dup rx eventfd %d: %w", src.RxEventFD, err)
	}
	return RingFDs{MemFD: memFD, TxEventFD: txFD, RxEventFD: rxFD}, nil
}

// CloseFDs closes every valid (>= 0) descriptor in fds.
func CloseFDs(fds RingFDs) {
	if fds.MemFD >= 0 {
		_ = unix.Close(fds.MemFD)
	}
	if fds.TxEventFD >= 0 {
		_ = unix.Close(fds.TxEventFD)
	}
	if fds.RxEventFD >= 0 {
		_ = unix.Close(fds.RxEventFD)
	}
}
