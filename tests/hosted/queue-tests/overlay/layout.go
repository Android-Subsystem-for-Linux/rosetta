//go:build arm64

// Package asl test-only overlay: the real Go asl declarations remain the only wire definition.
package asl

import (
	"encoding/binary"
	"fmt"
	"os"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"golang.org/x/sys/unix"
)

const shimQueuePC = uint64(0x10000)
const shimQueueSP = uint64(0x14000)
const shimQueueThread = uint32(7)

type shimQueueFixture struct {
	file                                      *os.File
	data                                      []byte
	as                                        *AddressSpace
	event                                     string
	reuse                                     string
	code                                      [4]uint32
	queueLength, contextOffset, contextLength int
	codeOffset                                int
	affineHits, queuedFallbacks               int
}

func shimQueueNew(reuse, event string) (*shimQueueFixture, error) {
	const align = int(hosted.ProtocolAlign)
	f := &shimQueueFixture{
		event: event,
		reuse: reuse,
		code:  [4]uint32{0x8b010000, 0xca110210, 0xd53bd042, 0xd4000001},
	}
	switch event {
	case "syscall", "interrupt":
	case "read":
		f.code[3] = 0xf9400021 // LDR X1,[X1]: destination is base, defined on fault.
	case "write":
		f.code[3] = 0xf9000020 // STR X0,[X1].
	default:
		return nil, fmt.Errorf("event must be syscall, read, write, or interrupt")
	}
	f.queueLength = (int(hosted.DispatchQueueBytes) + align - 1) &^ (align - 1)
	f.contextOffset = f.queueLength
	f.contextLength = int(hosted.ContextSlotsBytes)
	f.codeOffset = f.contextOffset + f.contextLength

	fd, err := unix.MemfdCreate("shim-queue-peer", unix.MFD_CLOEXEC)
	if err != nil {
		return nil, err
	}
	f.file = os.NewFile(uintptr(fd), "shim-queue-peer")
	if err := f.file.Truncate(int64(f.codeOffset + align)); err != nil {
		_ = f.file.Close()
		return nil, err
	}
	f.data, err = unix.Mmap(fd, 0, f.codeOffset+align, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = f.file.Close()
		return nil, err
	}
	rawQueue := (*hosted.DispatchQueue)(unsafe.Pointer(&f.data[0]))
	slots := unsafe.Slice((*hosted.ContextSlot)(unsafe.Pointer(&f.data[f.contextOffset])), hosted.MaxContextSlots)
	f.as = &AddressSpace{slots: slots}
	f.as.queue.init(rawQueue, reuse != "affine")
	for index, word := range f.code {
		binary.LittleEndian.PutUint32(f.data[f.codeOffset+index*4:], word)
	}
	return f, nil
}

func (f *shimQueueFixture) close() {
	_ = unix.Munmap(f.data)
	_ = f.file.Close()
}

func (f *shimQueueFixture) arguments() []string {
	return []string{
		fmt.Sprintf("--queue-offset=%d", 0),
		fmt.Sprintf("--queue-length=%d", f.queueLength),
		fmt.Sprintf("--context-offset=%d", f.contextOffset),
		fmt.Sprintf("--context-length=%d", f.contextLength),
		fmt.Sprintf("--code-offset=%d", f.codeOffset),
		fmt.Sprintf("--file-size=%d", len(f.data)),
	}
}
