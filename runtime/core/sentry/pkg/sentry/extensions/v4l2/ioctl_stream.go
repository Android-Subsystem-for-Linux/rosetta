//go:build linux || android

package v4l2

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

func (v *videoFD) ioctlStreamOn(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [4]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 0)

	v.mu.Lock()
	defer v.mu.Unlock()
	if isOutputType(bufType) {
		if len(v.outSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingOutput {
			return nil
		}
		if err := v.ensureDecoderLocked(); err != nil {
			return err
		}
		if len(v.outSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingOutput {
			return nil
		}
		v.streamingOutput = true
		for i := 0; v.streamingOutput && i < len(v.outSlots); i++ {
			s := v.outSlots[i]
			if s.queued && !s.sentHost {
				if err := v.sendOutputToHostLocked(ctx, s, 0); err != nil {
					v.streamingOutput = false
					return err
				}
			}
		}
		return nil
	}
	if isCaptureType(bufType) {
		if len(v.capSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingCap {
			return nil
		}
		if err := v.ensureDecoderLocked(); err != nil {
			return err
		}
		if len(v.capSlots) == 0 {
			return linuxerr.EINVAL
		}
		if v.streamingCap {
			return nil
		}
		v.streamingCap = true
		v.lastBufSent = false
		for i := 0; v.streamingCap && i < len(v.capSlots); i++ {
			s := v.capSlots[i]
			if s.queued && !s.sentHost {
				if err := v.sendCaptureToHostLocked(ctx, s); err != nil {
					v.streamingCap = false
					return err
				}
			}
		}
		return nil
	}
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlStreamOff(ctx context.Context, io usermem.IO, addr hostarch.Addr) error {
	var buf [4]byte
	if err := copyInStruct(ctx, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 0)

	v.mu.Lock()
	if isOutputType(bufType) {
		v.streamingOutput = false
		for _, s := range v.outSlots {
			s.queued = false
			s.sentHost = false
			s.done = false
		}
		v.doneOutput = nil
		v.draining = false
		v.eosReached = false
		v.lastBufSent = false
		shouldFlush := v.decoderCreated && v.client != nil
		client := v.client
		v.mu.Unlock()
		if shouldFlush {
			_ = client.flush()
		}
		v.wq.Notify(waiter.WritableEvents | waiter.ReadableEvents)
		return nil
	}
	if isCaptureType(bufType) {
		v.streamingCap = false
		client := v.client
		var toRelease []uint32
		for _, s := range v.capSlots {
			if s.frameHandle != 0 {
				toRelease = append(toRelease, s.index)
			}
			s.closeHostFDs()
			s.queued = false
			s.sentHost = false
			s.done = false
		}
		v.doneCapture = nil
		v.eosReached = false
		v.lastBufSent = false
		v.mu.Unlock()
		if client != nil {
			client.releaseCapture(0xffffffff)
			for _, idx := range toRelease {
				client.releaseCapture(idx)
			}
		}
		v.wq.Notify(waiter.ReadableEvents)
		return nil
	}
	v.mu.Unlock()
	return linuxerr.EINVAL
}

func (v *videoFD) ioctlExpBuf(t *kernel.Task, io usermem.IO, addr hostarch.Addr) error {
	var buf [sizeExportBuffer]byte
	if err := copyInStruct(t, io, addr, buf[:]); err != nil {
		return err
	}
	bufType := u32At(buf[:], 0)
	idx := u32At(buf[:], 4)
	plane := u32At(buf[:], 8)
	flags := u32At(buf[:], 12)
	if !isCaptureType(bufType) || plane != 0 {
		return linuxerr.EINVAL
	}

	v.mu.Lock()
	if int(idx) >= len(v.capSlots) {
		v.mu.Unlock()
		return linuxerr.EINVAL
	}
	s := v.capSlots[idx]
	frameHandle := s.frameHandle
	size := uint64(max(s.bytesUsed, v.capSizeImage))
	cpuReady := s.cpuReady
	fallbackObj := s.obj
	client := v.client
	dupToken := -1
	if s.tokenFD >= 0 {
		var err error
		dupToken, err = unix.FcntlInt(uintptr(s.tokenFD), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			v.mu.Unlock()
			return err
		}
	}
	dupFence := -1
	if s.fenceFD >= 0 {
		var err error
		dupFence, err = unix.FcntlInt(uintptr(s.fenceFD), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			v.mu.Unlock()
			if dupToken >= 0 {
				_ = unix.Close(dupToken)
			}
			return err
		}
	}
	if fallbackObj != nil {
		fallbackObj.IncRef()
	}
	v.mu.Unlock()
	defer func() {
		if fallbackObj != nil {
			fallbackObj.DecRef(t)
		}
	}()
	openFlags := uint32(linux.O_RDWR)
	if flags&linux.O_ACCMODE != 0 {
		openFlags = flags & linux.O_ACCMODE
	}
	desc, err := newVideoDmaBufFD(t, openFlags, dupToken, dupFence, frameHandle, size, cpuReady, client, fallbackObj)
	if err != nil {
		return err
	}
	defer desc.DecRef(t)
	fdNum, err := t.NewFDFrom(0, desc, kernel.FDFlags{CloseOnExec: flags&linux.O_CLOEXEC != 0})
	if err != nil {
		return err
	}
	put32(buf[:], 16, uint32(fdNum))
	if err := copyOutStruct(t, io, addr, buf[:]); err != nil {
		if removed := t.FDTable().Remove(t, fdNum); removed != nil {
			removed.DecRef(t)
		}
		return err
	}
	return nil
}

func readBufferBytesUsed(ctx context.Context, io usermem.IO, buf []byte, bufType uint32) (uint32, uint32, error) {
	if !isMplaneType(bufType) {
		return u32At(buf, offBufBytesUsed), 0, nil
	}
	numPlanes := u32At(buf, offBufLength)
	planesPtr := hostarch.Addr(u64At(buf, offBufM))
	if numPlanes == 0 || numPlanes > 8 || planesPtr == 0 {
		return 0, 0, linuxerr.EINVAL
	}
	var p [sizePlane]byte
	if err := copyInStruct(ctx, io, planesPtr, p[:]); err != nil {
		return 0, 0, err
	}
	return u32At(p[:], 0), u32At(p[:], offPlaneDataOff), nil
}

func writeBufferOut(
	ctx context.Context, io usermem.IO, addr hostarch.Addr,
	buf []byte, bufType, bytesUsed, length, mmapOffset, flags uint32, ptsUs int64, seq uint32,
) error {
	put32(buf, offBufFlags, flags)
	put32(buf, offBufField, v4l2FieldNone)
	tvSec := ptsUs / 1_000_000
	tvUsec := ptsUs % 1_000_000
	if tvUsec < 0 {
		tvSec--
		tvUsec += 1_000_000
	}
	putI64(buf, offBufTimestamp, tvSec)
	putI64(buf, offBufTimestamp+8, tvUsec)
	put32(buf, offBufSequence, seq)
	put32(buf, offBufMemory, v4l2MemoryMmap)

	if isMplaneType(bufType) {
		numPlanes := u32At(buf, offBufLength)
		planesPtr := hostarch.Addr(u64At(buf, offBufM))
		if numPlanes == 0 || numPlanes > 8 || planesPtr == 0 {
			return linuxerr.EINVAL
		}
		var p [sizePlane]byte
		put32(p[:], 0, bytesUsed)
		put32(p[:], 4, length)
		put32(p[:], offPlaneM, mmapOffset)
		put32(p[:], offPlaneDataOff, 0)
		if err := copyOutStruct(ctx, io, planesPtr, p[:]); err != nil {
			return err
		}
		put32(buf, offBufLength, 1)
	} else {
		put32(buf, offBufBytesUsed, bytesUsed)
		put32(buf, offBufM, mmapOffset)
		put32(buf, offBufLength, length)
	}
	return copyOutStruct(ctx, io, addr, buf)
}

func slotStateFlags(mapped, queued, done bool) uint32 {
	flags := uint32(v4l2BufFlagTimestampCopy)
	if mapped {
		flags |= v4l2BufFlagMapped
	}
	if queued {
		flags |= v4l2BufFlagQueued
	}
	if done {
		flags |= v4l2BufFlagDone
	}
	return flags
}
