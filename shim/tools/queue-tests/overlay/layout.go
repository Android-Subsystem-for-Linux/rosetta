//go:build arm64

// Test-only overlay: the real Go declarations remain the only wire definition.
package systrap

import (
	"encoding/binary"
	"fmt"
	"os"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"golang.org/x/sys/unix"
)

const shimQueueStub = uint64(1) << 47
const shimQueuePC = uint64(0x10000)
const shimQueueSP = uint64(0x14000)
const shimQueueThread = uint32(7)

type shimQueueFixture struct {
	file                                                                 *os.File
	data                                                                 []byte
	queue                                                                *contextQueue
	process                                                              *subprocess
	message                                                              *sysmsg.Msg
	event                                                                string
	code                                                                 [4]uint32
	queueLength, contextOffset, contextLength, messageOffset, codeOffset int
}

func shimQueueNew(event string) (*shimQueueFixture, error) {
	const page = 4096
	align := func(value int) int { return (value + page - 1) & ^(page - 1) }
	f := &shimQueueFixture{event: event, code: [4]uint32{0x8b010000, 0xca110210, 0xd53bd042, 0xd4000001}}
	switch event {
	case "syscall", "interrupt":
	case "read":
		f.code[3] = 0xf9400021 // LDR X1,[X1]: destination is base, defined on fault.
	case "write":
		f.code[3] = 0xf9000020 // STR X0,[X1].
	default:
		return nil, fmt.Errorf("event must be syscall, read, write, or interrupt")
	}
	f.queueLength = align(int(unsafe.Sizeof(contextQueue{})))
	f.contextOffset = f.queueLength
	f.contextLength = int(sysmsg.AllocatedSizeofThreadContextStruct) * (maxGuestContexts + 1)
	f.messageOffset = f.contextOffset + f.contextLength
	f.codeOffset = f.messageOffset + page
	fd, err := unix.MemfdCreate("shim-queue-peer", unix.MFD_CLOEXEC)
	if err != nil {
		return nil, err
	}
	f.file = os.NewFile(uintptr(fd), "shim-queue-peer")
	if err := f.file.Truncate(int64(f.codeOffset + page)); err != nil {
		f.file.Close()
		return nil, err
	}
	f.data, err = unix.Mmap(fd, 0, f.codeOffset+page, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		f.file.Close()
		return nil, err
	}
	f.queue = (*contextQueue)(unsafe.Pointer(&f.data[0]))
	f.queue.init()
	// The peer supplies the one existing execution thread. The real kick path
	// must not create another native stub when this test asks it to wake one.
	maxSysmsgThreads = 1
	f.process = &subprocess{contextQueue: f.queue, threadContextRegion: uintptr(unsafe.Pointer(&f.data[f.contextOffset])), numSysmsgThreads: 1}
	f.message = (*sysmsg.Msg)(unsafe.Pointer(&f.data[f.messageOffset]))
	f.message.Init(shimQueueThread)
	f.message.Self = shimQueueStub + uint64(f.messageOffset)
	f.message.State.Set(sysmsg.ThreadStateInitializing)
	for index, word := range f.code {
		binary.LittleEndian.PutUint32(f.data[f.codeOffset+index*4:], word)
	}
	return f, nil
}

func (f *shimQueueFixture) close() {
	unix.Munmap(f.data)
	f.file.Close()
}

func (f *shimQueueFixture) arguments() []string {
	return []string{
		fmt.Sprintf("--queue-offset=%d", 0), fmt.Sprintf("--queue-length=%d", f.queueLength),
		fmt.Sprintf("--context-offset=%d", f.contextOffset), fmt.Sprintf("--context-length=%d", f.contextLength),
		fmt.Sprintf("--message-offset=%d", f.messageOffset), fmt.Sprintf("--code-offset=%d", f.codeOffset),
		fmt.Sprintf("--file-size=%d", len(f.data)),
	}
}
