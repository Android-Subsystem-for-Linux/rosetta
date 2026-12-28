//go:build linux || android

package usb

import (
	"sync"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
)

const (
	urbPoolBucketMedium = 16 * 1024
	urbPoolBucketLarge  = 64 * 1024
	urbPoolMaxPerBucket = 8
)

func urbPageSize() uint64 {
	return uint64(hostarch.HostPageSize)
}

func urbSmallBucket() int {
	return max(4*1024, int(hostarch.HostPageSize))
}

// urbBlock is an off-heap anonymous mmap region holding one Linux LP64
// struct usbdevfs_urb (+ optional iso_frame_desc[]) followed by the aligned
// payload buffer. Because it lives outside Go's garbage-collected heap, the
// Android host kernel can safely write DMA/URB completion fields into urbPtr
// and payload across async SUBMITURB -> REAPURB syscalls.
type urbBlock struct {
	mem        []byte
	urbPtr     uintptr
	payloadOff int
	payloadLen int
	isoCount   int
}

func (b *urbBlock) headerBytes() []byte {
	return b.mem[:sizeURB+b.isoCount*sizeIsoPacketDesc]
}

func (b *urbBlock) payloadBytes() []byte {
	if b.payloadLen == 0 {
		return nil
	}
	return b.mem[b.payloadOff : b.payloadOff+b.payloadLen]
}

func (b *urbBlock) payloadPtr() uintptr {
	if b.payloadLen == 0 {
		return 0
	}
	return uintptr(unsafe.Pointer(&b.mem[b.payloadOff]))
}

// urbPool manages off-heap mmap slabs for one usbdevFD with a hard total memory cap.
type urbPool struct {
	mu          sync.Mutex
	inFlight    int64
	maxInFlight int64
	buckets     [3][][]byte
	closed      bool
}

func newURBPool(maxInFlight int64) *urbPool {
	return &urbPool{maxInFlight: maxInFlight}
}

func bucketIndex(size int) (int, int) {
	small := urbSmallBucket()
	switch {
	case size <= small:
		return 0, small
	case size <= urbPoolBucketMedium:
		return 1, urbPoolBucketMedium
	case size <= urbPoolBucketLarge:
		return 2, urbPoolBucketLarge
	default:
		return -1, int(hostdev.AlignUp(uint64(size), urbPageSize()))
	}
}

func (p *urbPool) alloc(isoCount, payloadLen int) (*urbBlock, error) {
	if isoCount < 0 || isoCount > maxISOPackets || payloadLen < 0 || payloadLen > maxURBBufferBytes {
		return nil, linuxerr.EINVAL
	}
	hdrSize := sizeURB + isoCount*sizeIsoPacketDesc
	payloadOff := int(hostdev.AlignUp(uint64(hdrSize), 16))
	need := payloadOff + payloadLen
	bIdx, allocSize := bucketIndex(need)

	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		return nil, linuxerr.ENODEV
	}
	if p.inFlight+int64(allocSize) > p.maxInFlight {
		p.mu.Unlock()
		return nil, linuxerr.ENOMEM
	}
	var mem []byte
	if bIdx >= 0 && len(p.buckets[bIdx]) > 0 {
		last := len(p.buckets[bIdx]) - 1
		mem = p.buckets[bIdx][last]
		p.buckets[bIdx] = p.buckets[bIdx][:last]
	}
	p.inFlight += int64(allocSize)
	p.mu.Unlock()

	if mem == nil {
		var err error
		mem, err = unix.Mmap(-1, 0, allocSize, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_PRIVATE|unix.MAP_ANONYMOUS)
		if err != nil {
			p.mu.Lock()
			p.inFlight -= int64(allocSize)
			p.mu.Unlock()
			return nil, err
		}
	} else {
		clear(mem[:hdrSize])
	}

	return &urbBlock{
		mem:        mem,
		urbPtr:     uintptr(unsafe.Pointer(&mem[0])),
		payloadOff: payloadOff,
		payloadLen: payloadLen,
		isoCount:   isoCount,
	}, nil
}

func (p *urbPool) release(b *urbBlock) {
	if b == nil || len(b.mem) == 0 {
		return
	}
	allocSize := len(b.mem)
	bIdx, bucketSize := bucketIndex(allocSize)

	p.mu.Lock()
	p.inFlight -= int64(allocSize)
	if !p.closed && bIdx >= 0 && allocSize == bucketSize && len(p.buckets[bIdx]) < urbPoolMaxPerBucket {
		p.buckets[bIdx] = append(p.buckets[bIdx], b.mem)
		p.mu.Unlock()
		b.mem = nil
		return
	}
	p.mu.Unlock()

	_ = unix.Munmap(b.mem)
	b.mem = nil
}

// destroy unmaps all cached pooled blocks. Caller must close hostFD first so the
// kernel has already cancelled any in-flight URBs before remaining blocks are freed.
func (p *urbPool) destroy() {
	p.mu.Lock()
	p.closed = true
	var toFree [][]byte
	for i := range p.buckets {
		toFree = append(toFree, p.buckets[i]...)
		p.buckets[i] = nil
	}
	p.mu.Unlock()
	for _, mem := range toFree {
		_ = unix.Munmap(mem)
	}
}
