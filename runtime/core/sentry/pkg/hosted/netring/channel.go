//go:build linux || android

package netring

import (
	"encoding/binary"
	"fmt"
	"os"
	"runtime"
	"sync"
	"sync/atomic"
	"time"
	"unsafe"

	abi "github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/netring"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip/link/sharedmem/pipe"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// Role identifies which side of a netring a Channel attaches to.
type Role int

const (
	// RoleHost is the engine end (TX = e2s, RX = s2e).
	RoleHost Role = iota
	// RolePeer is the container Sentry end (TX = s2e, RX = e2s).
	RolePeer
)

const (
	defaultRecvBatch = 32
	spinBudget       = 50 * time.Microsecond
	pushWaitBudget   = 5 * time.Millisecond
)

// Channel wraps one side of a sealed memfd netring using gVisor's
// sharedmem/pipe for variable-length contiguous frame transfer.
//
// Send* methods are safe for concurrent multi-producer callers (serialized by
// a process-local mutex); RecvBatch must be called by a single consumer
// goroutine. Lifecycle: call Shutdown() to wake the consumer, wait for the
// consumer goroutine to exit, then call Release() to unmap and close FDs.
type Channel struct {
	mem       []byte
	memFD     int
	txEventFD int
	rxFile    *os.File

	txNotify *atomic.Uint32
	txClosed *atomic.Uint32
	rxNotify *atomic.Uint32
	rxClosed *atomic.Uint32

	localClosed  atomic.Bool
	shutdownOnce sync.Once

	txMu     sync.Mutex
	released bool
	tx       pipe.Tx

	rx pipe.Rx
}

// Open validates seals and control metadata on fds.MemFD, mmaps the ring, and
// takes ownership of all three descriptors on success. On error, the caller
// still owns fds.
func Open(fds RingFDs, role Role) (*Channel, error) {
	if role != RoleHost && role != RolePeer {
		return nil, fmt.Errorf("netring: unknown role %d", role)
	}
	if fds.MemFD < 0 || fds.TxEventFD < 0 || fds.RxEventFD < 0 {
		return nil, fmt.Errorf("netring: invalid FDs %+v", fds)
	}
	seals, err := unix.FcntlInt(uintptr(fds.MemFD), unix.F_GET_SEALS, 0)
	if err != nil {
		return nil, fmt.Errorf("netring: F_GET_SEALS on fd %d: %w", fds.MemFD, err)
	}
	if seals&unix.F_SEAL_SHRINK == 0 {
		return nil, fmt.Errorf("netring: memfd %d missing F_SEAL_SHRINK (seals=%#x)", fds.MemFD, seals)
	}
	var st unix.Stat_t
	if err := unix.Fstat(fds.MemFD, &st); err != nil {
		return nil, fmt.Errorf("netring: fstat memfd %d: %w", fds.MemFD, err)
	}
	if st.Size < int64(abi.ControlSize) {
		return nil, fmt.Errorf("netring: memfd %d too small (%d bytes)", fds.MemFD, st.Size)
	}
	mem, err := unix.Mmap(fds.MemFD, 0, int(st.Size), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return nil, fmt.Errorf("netring: mmap memfd %d (%d bytes): %w", fds.MemFD, st.Size, err)
	}
	// SAFETY: mem is page-aligned and validated >= ControlSize >= sizeof(ControlHeader).
	hdr := (*abi.ControlHeader)(unsafe.Pointer(&mem[0]))
	if err := abi.ValidateControl(hdr, st.Size); err != nil {
		_ = unix.Munmap(mem)
		return nil, err
	}
	if err := unix.SetNonblock(fds.TxEventFD, true); err != nil {
		_ = unix.Munmap(mem)
		return nil, fmt.Errorf("netring: nonblock tx eventfd %d: %w", fds.TxEventFD, err)
	}
	if err := unix.SetNonblock(fds.RxEventFD, true); err != nil {
		_ = unix.Munmap(mem)
		return nil, fmt.Errorf("netring: nonblock rx eventfd %d: %w", fds.RxEventFD, err)
	}
	s2e := mem[hdr.S2EOffset : hdr.S2EOffset+hdr.S2ESize]
	e2s := mem[hdr.E2SOffset : hdr.E2SOffset+hdr.E2SSize]

	ch := &Channel{
		mem:       mem,
		memFD:     fds.MemFD,
		txEventFD: fds.TxEventFD,
		rxFile:    os.NewFile(uintptr(fds.RxEventFD), "netring-rx"),
	}
	switch role {
	case RoleHost:
		ch.tx.Init(e2s)
		ch.rx.Init(s2e)
		ch.txNotify, ch.txClosed = &hdr.E2SNotifyArmed, &hdr.E2SClosed
		ch.rxNotify, ch.rxClosed = &hdr.S2ENotifyArmed, &hdr.S2EClosed
	case RolePeer:
		ch.tx.Init(s2e)
		ch.rx.Init(e2s)
		ch.txNotify, ch.txClosed = &hdr.S2ENotifyArmed, &hdr.S2EClosed
		ch.rxNotify, ch.rxClosed = &hdr.E2SNotifyArmed, &hdr.E2SClosed
	default:
		_ = unix.Munmap(mem)
		return nil, fmt.Errorf("netring: unknown role %d", role)
	}
	return ch, nil
}

// Shutdown signals closure to both local consumer and remote peer without
// unmapping memory. Safe to call concurrently and multiple times.
func (c *Channel) Shutdown() {
	c.shutdownOnce.Do(func() {
		c.localClosed.Store(true)
		c.txMu.Lock()
		if !c.released {
			c.txClosed.Store(1)
			notifyEventFD(c.txEventFD)
		}
		c.txMu.Unlock()
		_ = c.rxFile.SetReadDeadline(time.Now())
	})
}

// Release unmaps shared memory and closes all three FDs. Must be called only
// after Shutdown() and after the RecvBatch consumer goroutine has exited.
func (c *Channel) Release() {
	c.Shutdown()
	c.txMu.Lock()
	if c.released {
		c.txMu.Unlock()
		return
	}
	c.released = true
	mem := c.mem
	c.mem = nil
	txFD := c.txEventFD
	memFD := c.memFD
	c.txEventFD = -1
	c.memFD = -1
	c.txMu.Unlock()

	if mem != nil {
		_ = unix.Munmap(mem)
	}
	if c.rxFile != nil {
		_ = c.rxFile.Close()
	}
	if txFD >= 0 {
		_ = unix.Close(txFD)
	}
	if memFD >= 0 {
		_ = unix.Close(memFD)
	}
}

// SendFrame writes one pre-encoded Ethernet frame directly into the TX ring
// without waiting. Returns false if the ring is full or closed.
func (c *Channel) SendFrame(hdr abi.FrameHeader, frame []byte) bool {
	return c.sendFrame(hdr, frame, 0)
}

// SendFrameWait writes one pre-encoded Ethernet frame into the TX ring,
// applying bounded backpressure on transient ring saturation so unicast GSO
// bursts do not suffer tail-drop retransmits while remaining deadlock-free.
func (c *Channel) SendFrameWait(hdr abi.FrameHeader, frame []byte) bool {
	return c.sendFrame(hdr, frame, pushWaitBudget)
}

func (c *Channel) sendFrame(hdr abi.FrameHeader, frame []byte, wait time.Duration) bool {
	if uint32(len(frame)) == 0 || uint32(len(frame)) > abi.MaxFrameBytes {
		return false
	}
	hdr.FrameLen = uint32(len(frame))
	need := uint64(abi.FrameHeaderSize + len(frame))
	var deadline time.Time
	for attempts := 0; ; attempts++ {
		c.txMu.Lock()
		if c.released || c.localClosed.Load() {
			c.txMu.Unlock()
			return false
		}
		slot := c.tx.Push(need)
		if slot != nil {
			abi.EncodeFrameHeader(slot, hdr)
			copy(slot[abi.FrameHeaderSize:], frame)
			c.tx.Flush()
			if c.txNotify.Load() != 0 && c.txNotify.CompareAndSwap(1, 0) {
				notifyEventFD(c.txEventFD)
			}
			c.txMu.Unlock()
			return true
		}
		if c.txNotify.Load() != 0 && c.txNotify.CompareAndSwap(1, 0) {
			notifyEventFD(c.txEventFD)
		}
		c.txMu.Unlock()
		if wait <= 0 {
			return false
		}
		if attempts == 0 {
			deadline = time.Now().Add(wait)
		} else if !time.Now().Before(deadline) {
			return false
		}
		backoffPush(attempts)
	}
}

// SendPacket writes a single PacketBuffer directly from its view slices into
// the TX ring without waiting.
func (c *Channel) SendPacket(pkt *stack.PacketBuffer) bool {
	return c.sendPacket(pkt, 0)
}

// SendPacketWait writes a single PacketBuffer into the TX ring with bounded
// backpressure on transient saturation.
func (c *Channel) SendPacketWait(pkt *stack.PacketBuffer) bool {
	return c.sendPacket(pkt, pushWaitBudget)
}

func (c *Channel) sendPacket(pkt *stack.PacketBuffer, wait time.Duration) bool {
	size := pkt.Size()
	if size <= 0 || uint32(size) > abi.MaxFrameBytes {
		return false
	}
	need := uint64(abi.FrameHeaderSize + size)
	var deadline time.Time
	for attempts := 0; ; attempts++ {
		c.txMu.Lock()
		if c.released || c.localClosed.Load() {
			c.txMu.Unlock()
			return false
		}
		slot := c.tx.Push(need)
		if slot != nil {
			abi.EncodeFrameHeader(slot, packetFrameHeader(pkt, uint32(size)))
			dst := slot[abi.FrameHeaderSize:]
			for _, s := range pkt.AsSlices() {
				n := copy(dst, s)
				dst = dst[n:]
			}
			c.tx.Flush()
			if c.txNotify.Load() != 0 && c.txNotify.CompareAndSwap(1, 0) {
				notifyEventFD(c.txEventFD)
			}
			c.txMu.Unlock()
			return true
		}
		if c.txNotify.Load() != 0 && c.txNotify.CompareAndSwap(1, 0) {
			notifyEventFD(c.txEventFD)
		}
		c.txMu.Unlock()
		if wait <= 0 {
			return false
		}
		if attempts == 0 {
			deadline = time.Now().Add(wait)
		} else if !time.Now().Before(deadline) {
			return false
		}
		backoffPush(attempts)
	}
}

// SendBatch writes a list of PacketBuffers into the TX ring with bounded
// backpressure on transient saturation and at most one eventfd notification
// per flush. Returns the count transmitted.
func (c *Channel) SendBatch(pkts stack.PacketBufferList) int {
	slice := pkts.AsSlice()
	sent := 0
	var deadline time.Time
	attempts := 0
	for idx := 0; idx < len(slice); {
		batchSent, closed := c.pushPacketSlice(slice, &idx)
		sent += batchSent
		if closed || idx >= len(slice) {
			break
		}
		if batchSent > 0 {
			attempts = 0
			continue
		}
		if attempts == 0 {
			deadline = time.Now().Add(pushWaitBudget)
		} else if !time.Now().Before(deadline) {
			break
		}
		backoffPush(attempts)
		attempts++
	}
	return sent
}

func (c *Channel) pushPacketSlice(slice []*stack.PacketBuffer, idx *int) (int, bool) {
	c.txMu.Lock()
	if c.released || c.localClosed.Load() {
		c.txMu.Unlock()
		return 0, true
	}
	batchSent := 0
	for *idx < len(slice) {
		pkt := slice[*idx]
		size := pkt.Size()
		if size <= 0 || uint32(size) > abi.MaxFrameBytes {
			*idx++
			continue
		}
		slot := c.tx.Push(uint64(abi.FrameHeaderSize + size))
		if slot == nil {
			break
		}
		abi.EncodeFrameHeader(slot, packetFrameHeader(pkt, uint32(size)))
		dst := slot[abi.FrameHeaderSize:]
		for _, s := range pkt.AsSlices() {
			n := copy(dst, s)
			dst = dst[n:]
		}
		batchSent++
		*idx++
	}
	if batchSent > 0 {
		c.tx.Flush()
	}
	if (batchSent > 0 || *idx < len(slice)) && c.txNotify.Load() != 0 && c.txNotify.CompareAndSwap(1, 0) {
		notifyEventFD(c.txEventFD)
	}
	c.txMu.Unlock()
	return batchSent, false
}

func backoffPush(attempt int) {
	if attempt < 32 {
		runtime.Gosched()
		return
	}
	time.Sleep(100 * time.Microsecond)
}

func packetFrameHeader(pkt *stack.PacketBuffer, frameLen uint32) abi.FrameHeader {
	hdr := abi.FrameHeader{FrameLen: frameLen}
	switch pkt.GSOOptions.Type {
	case stack.GSOTCPv4:
		hdr.GSOSize = pkt.GSOOptions.MSS
		hdr.Flags = abi.FlagGSOTCPv4
	case stack.GSOTCPv6:
		hdr.GSOSize = pkt.GSOOptions.MSS
		hdr.Flags = abi.FlagGSOTCPv6
	}
	return hdr
}

// RecvBatch blocks until at least one frame arrives or the channel closes,
// invoking handle on up to maxBatch frames before flushing RX slots back.
// The frame slice passed to handle is only valid for the duration of handle.
func (c *Channel) RecvBatch(maxBatch int, handle func(hdr abi.FrameHeader, frame []byte)) (int, bool) {
	if maxBatch <= 0 {
		maxBatch = defaultRecvBatch
	}
	var evBuf [8]byte
	for {
		if n := c.drainBatch(maxBatch, handle); n > 0 {
			return n, true
		}
		if c.localClosed.Load() {
			return 0, false
		}
		if c.rxClosed.Load() != 0 {
			if n := c.drainBatch(maxBatch, handle); n > 0 {
				return n, true
			}
			return 0, false
		}
		if n, ok := c.spinForFrames(maxBatch, handle); n > 0 || !ok {
			return n, ok
		}
		// Dekker handshake: publish sleep intent before final re-check so
		// producer cannot miss waking us.
		c.rxNotify.Store(1)
		if n := c.drainBatch(maxBatch, handle); n > 0 {
			c.rxNotify.Store(0)
			return n, true
		}
		if c.localClosed.Load() || c.rxClosed.Load() != 0 {
			c.rxNotify.Store(0)
			if n := c.drainBatch(maxBatch, handle); n > 0 {
				return n, true
			}
			return 0, false
		}
		_, err := c.rxFile.Read(evBuf[:])
		c.rxNotify.Store(0)
		if err != nil && c.localClosed.Load() {
			return 0, false
		}
	}
}

func (c *Channel) drainBatch(maxBatch int, handle func(hdr abi.FrameHeader, frame []byte)) int {
	pulled := 0
	delivered := 0
	for pulled < maxBatch {
		slot := c.rx.Pull()
		if slot == nil {
			break
		}
		pulled++
		if len(slot) >= abi.FrameHeaderSize {
			hdr := abi.DecodeFrameHeader(slot)
			end := uint64(abi.FrameHeaderSize) + uint64(hdr.FrameLen)
			if hdr.FrameLen > 0 && end <= uint64(len(slot)) {
				handle(hdr, slot[abi.FrameHeaderSize:end])
				delivered++
			}
		}
	}
	if pulled > 0 {
		c.rx.Flush()
	}
	return delivered
}

func (c *Channel) spinForFrames(maxBatch int, handle func(hdr abi.FrameHeader, frame []byte)) (int, bool) {
	if runtime.NumCPU() <= 1 {
		return 0, true
	}
	deadline := time.Now().Add(spinBudget)
	for i := 0; ; i++ {
		if n := c.drainBatch(maxBatch, handle); n > 0 {
			return n, true
		}
		if c.localClosed.Load() {
			return 0, false
		}
		if c.rxClosed.Load() != 0 {
			// Return to RecvBatch's close check so a final drainBatch flushes
			// any frame committed concurrently with peer shutdown.
			return 0, true
		}
		if i&15 == 15 && !time.Now().Before(deadline) {
			return 0, true
		}
		runtime.Gosched()
	}
}

func notifyEventFD(fd int) {
	var one [8]byte
	binary.LittleEndian.PutUint64(one[:], 1)
	// Non-blocking eventfd write; EAGAIN only occurs on uint64 saturation.
	_, _ = unix.Write(fd, one[:])
}
