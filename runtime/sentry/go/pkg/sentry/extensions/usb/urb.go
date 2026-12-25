//go:build linux || android

package usb

import (
	"encoding/binary"
	"errors"
	"time"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/ktime"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

// releaseURBBlock returns u.block to fd.pool once all in-flight DISCARDURB ioctls
// targeting u.hostPtr have completed, preventing slab reuse during cancellation.
func (fd *usbdevFD) releaseURBBlock(u *pendingURB) {
	fd.mu.Lock()
	u.releaseWhenDone = true
	var blk *urbBlock
	if u.discardInFlight == 0 {
		blk = u.block
		u.block = nil
	}
	fd.mu.Unlock()
	if blk != nil {
		fd.pool.release(blk)
	}
}

func (fd *usbdevFD) finishDiscard(u *pendingURB) {
	fd.mu.Lock()
	u.discardInFlight--
	var blk *urbBlock
	if u.discardInFlight == 0 && u.releaseWhenDone {
		blk = u.block
		u.block = nil
	}
	fd.mu.Unlock()
	if blk != nil {
		fd.pool.release(blk)
	}
}

// ioctlControl executes synchronous USBDEVFS_CONTROL through the interruptible
// async URB path so timeout=0 or stalled endpoints respond immediately to SIGKILL.
func (fd *usbdevFD) ioctlControl(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uintptr, error) {
	var raw [sizeCtrlTransfer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, raw[:], len(raw)); err != nil {
		return 0, err
	}
	reqType := raw[offCtrlReqType]
	wLength := int(binary.LittleEndian.Uint16(raw[offCtrlLength : offCtrlLength+2]))
	timeoutMs := binary.LittleEndian.Uint32(raw[offCtrlTimeout : offCtrlTimeout+4])
	dataPtr := hostarch.Addr(binary.LittleEndian.Uint64(raw[offCtrlData : offCtrlData+8]))
	if wLength > maxControlTransferBytes {
		return 0, linuxerr.EINVAL
	}
	isIn := reqType&0x80 != 0

	block, err := fd.pool.alloc(0, 8+wLength)
	if err != nil {
		return 0, err
	}
	payload := block.payloadBytes()
	copy(payload[:8], raw[:8])
	if !isIn && wLength > 0 {
		if _, err := io.CopyIn(ctx, dataPtr, payload[8:8+wLength], usermem.IOOpts{}); err != nil {
			fd.pool.release(block)
			return 0, err
		}
	}

	hdr := block.headerBytes()
	hdr[offURBType] = urbTypeControl
	hdr[offURBEndpoint] = reqType & 0x80
	binary.LittleEndian.PutUint64(hdr[offURBBuffer:offURBBuffer+8], uint64(block.payloadPtr()))
	binary.LittleEndian.PutUint32(hdr[offURBBufferLen:offURBBufferLen+4], uint32(8+wLength))

	u := &pendingURB{
		block:     block,
		hostPtr:   block.urbPtr,
		urbType:   urbTypeControl,
		endpoint:  reqType & 0x80,
		isIn:      isIn,
		bufferLen: 8 + wLength,
		syncDone:  make(chan struct{}),
	}
	actual, err := fd.runSyncURB(ctx, u, timeoutMs)
	if err != nil {
		return 0, err
	}
	defer fd.releaseURBBlock(u)
	if isIn && actual > 0 {
		if actual > wLength {
			actual = wLength
		}
		if _, err := io.CopyOut(ctx, dataPtr, payload[8:8+actual], usermem.IOOpts{}); err != nil {
			return 0, err
		}
	}
	return uintptr(actual), nil
}

// ioctlBulk executes synchronous USBDEVFS_BULK through the interruptible async URB path.
func (fd *usbdevFD) ioctlBulk(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uintptr, error) {
	var raw [sizeBulkTransfer]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, raw[:], len(raw)); err != nil {
		return 0, err
	}
	ep := binary.LittleEndian.Uint32(raw[offBulkEP : offBulkEP+4])
	length := binary.LittleEndian.Uint32(raw[offBulkLen : offBulkLen+4])
	timeoutMs := binary.LittleEndian.Uint32(raw[offBulkTimeout : offBulkTimeout+4])
	dataPtr := hostarch.Addr(binary.LittleEndian.Uint64(raw[offBulkData : offBulkData+8]))
	if ep > 0xff || length > maxURBBufferBytes {
		return 0, linuxerr.EINVAL
	}
	epByte := uint8(ep)
	isIn := epByte&0x80 != 0

	block, err := fd.pool.alloc(0, int(length))
	if err != nil {
		return 0, err
	}
	payload := block.payloadBytes()
	if !isIn && length > 0 {
		if _, err := io.CopyIn(ctx, dataPtr, payload, usermem.IOOpts{}); err != nil {
			fd.pool.release(block)
			return 0, err
		}
	}

	hdr := block.headerBytes()
	hdr[offURBType] = urbTypeBulk
	hdr[offURBEndpoint] = epByte
	binary.LittleEndian.PutUint64(hdr[offURBBuffer:offURBBuffer+8], uint64(block.payloadPtr()))
	binary.LittleEndian.PutUint32(hdr[offURBBufferLen:offURBBufferLen+4], length)

	u := &pendingURB{
		block:     block,
		hostPtr:   block.urbPtr,
		urbType:   urbTypeBulk,
		endpoint:  epByte,
		isIn:      isIn,
		bufferLen: int(length),
		syncDone:  make(chan struct{}),
	}
	actual, err := fd.runSyncURB(ctx, u, timeoutMs)
	if err != nil {
		return 0, err
	}
	defer fd.releaseURBBlock(u)
	if isIn && actual > 0 {
		if actual > int(length) {
			actual = int(length)
		}
		if _, err := io.CopyOut(ctx, dataPtr, payload[:actual], usermem.IOOpts{}); err != nil {
			return 0, err
		}
	}
	return uintptr(actual), nil
}

func (fd *usbdevFD) runSyncURB(ctx context.Context, u *pendingURB, timeoutMs uint32) (int, error) {
	// Register in inflight BEFORE submitting so a concurrent REAPURB thread
	// can always find and complete u.syncDone.
	fd.mu.Lock()
	fd.inflight[u.hostPtr] = u
	fd.mu.Unlock()

	if _, err := hostIoctlAddr(fd.hostFD, usbdevfsSubmitURB, u.hostPtr); err != nil {
		fd.mu.Lock()
		delete(fd.inflight, u.hostPtr)
		fd.mu.Unlock()
		fd.pool.release(u.block)
		u.block = nil
		return 0, err
	}

	t := kernel.TaskFromContext(ctx)
	haveDeadline := timeoutMs > 0 && t != nil
	var deadline ktime.Time
	if haveDeadline {
		deadline = t.Kernel().MonotonicClock().Now().Add(time.Duration(timeoutMs) * time.Millisecond)
	}

	// Register waiter BEFORE reaping to avoid EPOLLET lost wakeups.
	we, ch := waiter.NewChannelEntry(waiter.WritableEvents | waiter.EventErr | waiter.EventHUp)
	_ = fd.EventRegister(&we)
	defer fd.EventUnregister(&we)

	for {
		select {
		case <-u.syncDone:
			return fd.finishSyncURB(u)
		default:
		}

		if err := fd.drainReapsForSync(u); err != nil {
			<-u.syncDone
			return fd.finishSyncURB(u)
		}

		// Re-check syncDone after draining in case a concurrent REAPURB thread
		// completed u between our drain loop and waiting on ch.
		select {
		case <-u.syncDone:
			return fd.finishSyncURB(u)
		default:
		}

		if t == nil {
			select {
			case <-u.syncDone:
				return fd.finishSyncURB(u)
			case <-ch:
			}
			continue
		}
		if err := t.BlockWithDeadline(ch, haveDeadline, deadline); err != nil {
			return fd.abortSyncURB(u, err)
		}
	}
}

func (fd *usbdevFD) drainReapsForSync(u *pendingURB) error {
	for {
		done, err := fd.reapHostOnce(false)
		if err != nil {
			if errors.Is(err, linuxerr.EAGAIN) {
				return nil
			}
			return err
		}
		if done {
			select {
			case <-u.syncDone:
				return nil
			default:
			}
		}
	}
}

func (fd *usbdevFD) abortSyncURB(u *pendingURB, blockErr error) (int, error) {
	fd.mu.Lock()
	_, stillInflight := fd.inflight[u.hostPtr]
	alreadyClosed := u.syncDoneClosed
	if stillInflight && !alreadyClosed {
		u.syncAbandoned = true
		u.discardInFlight++
	}
	hostPtr := u.hostPtr
	fd.mu.Unlock()

	if !stillInflight || alreadyClosed {
		// Completed or failed concurrently right before the lock; return its outcome.
		<-u.syncDone
		return fd.finishSyncURB(u)
	}
	_, _ = hostIoctlAddr(fd.hostFD, usbdevfsDiscardURB, hostPtr)
	fd.finishDiscard(u)
	if errors.Is(blockErr, linuxerr.ETIMEDOUT) {
		return 0, linuxerr.ETIMEDOUT
	}
	return 0, linuxerr.ConvertIntr(blockErr, linuxerr.ERESTARTSYS)
}

func (fd *usbdevFD) finishSyncURB(u *pendingURB) (int, error) {
	// If syncErr is set, USBDEVFS_REAPURBNDELAY returned a non-EAGAIN error before
	// returning u.hostPtr; keep u in fd.inflight until reaped or Release() closes hostFD.
	if u.syncErr != nil {
		return 0, u.syncErr
	}
	if u.syncStatus < 0 {
		fd.releaseURBBlock(u)
		return 0, linuxerr.ErrorFromUnix(unix.Errno(-u.syncStatus))
	}
	return int(u.syncActual), nil
}

type parsedSubmitURB struct {
	guestHdr [sizeURB]byte
	urbType  uint8
	endpoint uint8
	bufAddr  hostarch.Addr
	bufLen   int
	isoCount int
}

func parseSubmitURB(ctx context.Context, io usermem.IO, guestUrbAddr hostarch.Addr) (parsedSubmitURB, error) {
	var p parsedSubmitURB
	if err := hostdev.CopyInStruct(ctx, io, guestUrbAddr, p.guestHdr[:], sizeURB); err != nil {
		return p, err
	}
	p.urbType = p.guestHdr[offURBType]
	p.endpoint = p.guestHdr[offURBEndpoint]
	p.bufAddr = hostarch.Addr(binary.LittleEndian.Uint64(p.guestHdr[offURBBuffer : offURBBuffer+8]))
	bufLen := int32(binary.LittleEndian.Uint32(p.guestHdr[offURBBufferLen : offURBBufferLen+4]))
	numPktsOrStream := binary.LittleEndian.Uint32(p.guestHdr[offURBNumPackets : offURBNumPackets+4])
	signr := binary.LittleEndian.Uint32(p.guestHdr[offURBSignr : offURBSignr+4])

	if signr != 0 || bufLen < 0 || int(bufLen) > maxURBBufferBytes {
		return p, linuxerr.EINVAL
	}
	p.bufLen = int(bufLen)
	switch p.urbType {
	case urbTypeISO:
		if int32(numPktsOrStream) <= 0 || numPktsOrStream > maxISOPackets {
			return p, linuxerr.EINVAL
		}
		p.isoCount = int(numPktsOrStream)
	case urbTypeControl:
		if bufLen < 8 {
			return p, linuxerr.EINVAL
		}
	case urbTypeInterrupt, urbTypeBulk:
	default:
		return p, linuxerr.EINVAL
	}
	return p, nil
}

func copyInURBPayload(ctx context.Context, io usermem.IO, p *parsedSubmitURB, payload []byte) (bool, error) {
	isIn := p.endpoint&0x80 != 0
	if p.urbType == urbTypeControl {
		// Always copy the 8-byte setup packet first; bmRequestType bit 7 defines direction.
		if _, err := io.CopyIn(ctx, p.bufAddr, payload[:8], usermem.IOOpts{}); err != nil {
			return false, err
		}
		isIn = payload[0]&0x80 != 0
		if !isIn && p.bufLen > 8 {
			if _, err := io.CopyIn(ctx, p.bufAddr+8, payload[8:], usermem.IOOpts{}); err != nil {
				return false, err
			}
		}
		return isIn, nil
	}
	if !isIn && p.bufLen > 0 {
		if _, err := io.CopyIn(ctx, p.bufAddr, payload, usermem.IOOpts{}); err != nil {
			return false, err
		}
	}
	return isIn, nil
}

func copyInISOPackets(ctx context.Context, io usermem.IO, guestUrbAddr hostarch.Addr, hostHdr []byte, isoCount, bufLen int) ([]uint32, error) {
	if isoCount == 0 {
		return nil, nil
	}
	isoBytes := isoCount * sizeIsoPacketDesc
	if err := hostdev.CopyInStruct(ctx, io, guestUrbAddr+sizeURB, hostHdr[sizeURB:sizeURB+isoBytes], isoBytes); err != nil {
		return nil, err
	}
	isoLens := make([]uint32, isoCount)
	var total uint64
	for i := range isoCount {
		off := sizeURB + i*sizeIsoPacketDesc
		l := binary.LittleEndian.Uint32(hostHdr[off : off+4])
		isoLens[i] = l
		total += uint64(l)
	}
	if total > uint64(bufLen) {
		return nil, linuxerr.EINVAL
	}
	return isoLens, nil
}

func (fd *usbdevFD) ioctlSubmitURB(ctx context.Context, io usermem.IO, guestUrbAddr hostarch.Addr) error {
	p, err := parseSubmitURB(ctx, io, guestUrbAddr)
	if err != nil {
		return err
	}
	block, err := fd.pool.alloc(p.isoCount, p.bufLen)
	if err != nil {
		return err
	}
	hostHdr := block.headerBytes()
	copy(hostHdr[:sizeURB], p.guestHdr[:])

	isoLens, err := copyInISOPackets(ctx, io, guestUrbAddr, hostHdr, p.isoCount, p.bufLen)
	if err != nil {
		fd.pool.release(block)
		return err
	}
	isIn, err := copyInURBPayload(ctx, io, &p, block.payloadBytes())
	if err != nil {
		fd.pool.release(block)
		return err
	}

	// Patch host URB pointers; never pass guest signr/usercontext to host kernel.
	binary.LittleEndian.PutUint64(hostHdr[offURBBuffer:offURBBuffer+8], uint64(block.payloadPtr()))
	binary.LittleEndian.PutUint32(hostHdr[offURBSignr:offURBSignr+4], 0)
	binary.LittleEndian.PutUint64(hostHdr[offURBUserContext:offURBUserContext+8], 0)

	u := &pendingURB{
		block:        block,
		hostPtr:      block.urbPtr,
		guestUrbAddr: guestUrbAddr,
		guestBufAddr: p.bufAddr,
		urbType:      p.urbType,
		endpoint:     p.endpoint,
		isIn:         isIn,
		bufferLen:    p.bufLen,
		isoLens:      isoLens,
	}

	// Insert into inflight BEFORE invoking host SUBMITURB to close the submit/reap race.
	fd.mu.Lock()
	fd.inflight[u.hostPtr] = u
	fd.mu.Unlock()

	if _, err := hostIoctlAddr(fd.hostFD, usbdevfsSubmitURB, u.hostPtr); err != nil {
		fd.mu.Lock()
		delete(fd.inflight, u.hostPtr)
		fd.mu.Unlock()
		fd.releaseURBBlock(u)
		return err
	}
	return nil
}

func (fd *usbdevFD) ioctlDiscardURB(guestUrbAddr hostarch.Addr) error {
	fd.mu.Lock()
	var target *pendingURB
	for _, u := range fd.inflight {
		if u.syncDone == nil && u.guestUrbAddr == guestUrbAddr {
			u.discardInFlight++
			target = u
			break
		}
	}
	fd.mu.Unlock()
	if target == nil {
		return linuxerr.EINVAL
	}
	// Hold discardInFlight across host DISCARDURB so hostPtr cannot be recycled
	// into a new URB if a concurrent REAPURB completes target in parallel.
	_, err := hostIoctlAddr(fd.hostFD, usbdevfsDiscardURB, target.hostPtr)
	fd.finishDiscard(target)
	return err
}

func (fd *usbdevFD) popReapedAsync() *pendingURB {
	fd.mu.Lock()
	defer fd.mu.Unlock()
	if len(fd.reapedAsync) == 0 {
		return nil
	}
	u := fd.reapedAsync[0]
	fd.reapedAsync = fd.reapedAsync[1:]
	return u
}

// reapHostOnce invokes non-blocking USBDEVFS_REAPURBNDELAY on hostFD.
// If forAsync is true, any guest async URB is queued onto reapedAsync for the
// caller to pop; sync URBs always complete their syncDone channel and notify fd.wq.
func (fd *usbdevFD) reapHostOnce(forAsync bool) (bool, error) {
	var reapedPtr uintptr
	if _, err := hostIoctlPtr(fd.hostFD, usbdevfsReapURBNDelay, unsafe.Pointer(&reapedPtr)); err != nil {
		if !errors.Is(err, linuxerr.EAGAIN) {
			fd.failAllSyncURBs(err)
		}
		return false, err
	}

	var (
		u         *pendingURB
		ok        bool
		abandoned bool
		releaseBk *urbBlock
	)
	fd.mu.Lock()
	u, ok = fd.inflight[reapedPtr]
	if ok {
		delete(fd.inflight, reapedPtr)
		if u.syncDone != nil {
			abandoned = u.syncAbandoned || u.syncDoneClosed
			if abandoned {
				u.releaseWhenDone = true
				if u.discardInFlight == 0 {
					releaseBk = u.block
					u.block = nil
				}
			} else {
				hdr := u.block.headerBytes()
				u.syncStatus = int32(binary.LittleEndian.Uint32(hdr[offURBStatus : offURBStatus+4]))
				u.syncActual = int32(binary.LittleEndian.Uint32(hdr[offURBActualLen : offURBActualLen+4]))
			}
			if !u.syncDoneClosed {
				u.syncDoneClosed = true
				close(u.syncDone)
			}
		} else {
			fd.reapedAsync = append(fd.reapedAsync, u)
		}
	}
	fd.mu.Unlock()

	if !ok {
		return false, nil
	}
	if releaseBk != nil {
		fd.pool.release(releaseBk)
	}
	if u.syncDone != nil {
		if !abandoned {
			fd.wq.Notify(waiter.WritableEvents)
		}
		return true, nil
	}
	if !forAsync {
		fd.wq.Notify(waiter.WritableEvents)
	}
	return true, nil
}

func (fd *usbdevFD) failAllSyncURBs(err error) {
	notified := false
	fd.mu.Lock()
	for _, u := range fd.inflight {
		if u.syncDone != nil && !u.syncDoneClosed {
			// Keep u in fd.inflight without freeing u.block until reaped or
			// Release() closes hostFD (kernel usb_kill_urb).
			u.syncErr = err
			u.syncAbandoned = true
			u.syncDoneClosed = true
			close(u.syncDone)
			notified = true
		}
	}
	fd.mu.Unlock()
	if notified {
		fd.wq.Notify(waiter.WritableEvents | waiter.EventErr | waiter.EventHUp)
	}
}

func (fd *usbdevFD) ioctlReapURB(ctx context.Context, io usermem.IO, outPtrAddr hostarch.Addr, blocking bool) error {
	if u := fd.popReapedAsync(); u != nil {
		return fd.copyOutAsyncURB(ctx, io, outPtrAddr, u)
	}

	var (
		we waiter.Entry
		ch chan struct{}
	)
	if blocking {
		// Register before first non-blocking check to avoid EPOLLET edge loss.
		we, ch = waiter.NewChannelEntry(waiter.WritableEvents | waiter.EventErr | waiter.EventHUp)
		_ = fd.EventRegister(&we)
		defer fd.EventUnregister(&we)
	}

	for {
		if u := fd.popReapedAsync(); u != nil {
			return fd.copyOutAsyncURB(ctx, io, outPtrAddr, u)
		}
		_, err := fd.reapHostOnce(true)
		if err == nil {
			continue
		}
		if !errors.Is(err, linuxerr.EAGAIN) {
			return err
		}
		if !blocking {
			return linuxerr.EAGAIN
		}
		t := kernel.TaskFromContext(ctx)
		if t == nil {
			<-ch
			continue
		}
		if err := t.Block(ch); err != nil {
			return linuxerr.ConvertIntr(err, linuxerr.ERESTARTSYS)
		}
	}
}

func (fd *usbdevFD) copyOutAsyncURB(ctx context.Context, io usermem.IO, outPtrAddr hostarch.Addr, u *pendingURB) error {
	defer fd.releaseURBBlock(u)
	hdr := u.block.headerBytes()
	payload := u.block.payloadBytes()
	actualLen := int(int32(binary.LittleEndian.Uint32(hdr[offURBActualLen : offURBActualLen+4])))

	if u.isIn {
		switch u.urbType {
		case urbTypeControl:
			if actualLen > 0 && u.bufferLen > 8 {
				n := min(actualLen, u.bufferLen-8)
				if _, err := io.CopyOut(ctx, u.guestBufAddr+8, payload[8:8+n], usermem.IOOpts{}); err != nil {
					return err
				}
			}
		case urbTypeISO:
			offset := 0
			for i, pktLen := range u.isoLens {
				pOff := sizeURB + i*sizeIsoPacketDesc
				pktActual := int(binary.LittleEndian.Uint32(hdr[pOff+4 : pOff+8]))
				if pktActual > 0 && offset < len(payload) {
					n := min(pktActual, len(payload)-offset)
					if _, err := io.CopyOut(ctx, u.guestBufAddr+hostarch.Addr(offset), payload[offset:offset+n], usermem.IOOpts{}); err != nil {
						return err
					}
				}
				offset += int(pktLen)
			}
		default:
			if actualLen > 0 && len(payload) > 0 {
				n := min(actualLen, len(payload))
				if _, err := io.CopyOut(ctx, u.guestBufAddr, payload[:n], usermem.IOOpts{}); err != nil {
					return err
				}
			}
		}
	}

	// Copy back completion fields: status (4B @4), actual_length (4B @28),
	// start_frame (4B @32), error_count (4B @40), and ISO packet descriptors.
	if err := hostdev.CopyOutStruct(ctx, io, u.guestUrbAddr+offURBStatus, hdr[offURBStatus:offURBStatus+4], 4); err != nil {
		return err
	}
	if err := hostdev.CopyOutStruct(ctx, io, u.guestUrbAddr+offURBActualLen, hdr[offURBActualLen:offURBActualLen+8], 8); err != nil {
		return err
	}
	if err := hostdev.CopyOutStruct(ctx, io, u.guestUrbAddr+offURBErrorCount, hdr[offURBErrorCount:offURBErrorCount+4], 4); err != nil {
		return err
	}
	if len(u.isoLens) > 0 {
		isoBytes := len(u.isoLens) * sizeIsoPacketDesc
		if err := hostdev.CopyOutStruct(ctx, io, u.guestUrbAddr+sizeURB, hdr[sizeURB:sizeURB+isoBytes], isoBytes); err != nil {
			return err
		}
	}

	var guestPtrBuf [8]byte
	binary.LittleEndian.PutUint64(guestPtrBuf[:], uint64(u.guestUrbAddr))
	return hostdev.CopyOutStruct(ctx, io, outPtrAddr, guestPtrBuf[:], len(guestPtrBuf))
}
