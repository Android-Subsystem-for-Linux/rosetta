//go:build arm64

package asl

import (
	"bytes"
	"context"
	"fmt"
	"os"
	"sync/atomic"
	"time"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"golang.org/x/sys/unix"
)

// ShimProbeRun drives the actual asl mappingChannel.call implementation against
// the Rust test peer, including markDead cancellation on peer exit.
func ShimProbeRun(path string, timeout time.Duration) error {
	if timeout <= 0 {
		return fmt.Errorf("timeout must be positive")
	}
	fd, err := unix.MemfdCreate("shim-syscall-peer", unix.MFD_CLOEXEC)
	if err != nil {
		return fmt.Errorf("memfd: %w", err)
	}
	file := os.NewFile(uintptr(fd), "shim-syscall-peer")
	defer func() { _ = file.Close() }()
	if err := file.Truncate(16384); err != nil {
		return err
	}
	pattern := make([]byte, 8192)
	for index := range pattern {
		pattern[index] = byte(index*37 + 11)
	}
	if n, err := file.WriteAt(pattern, 8192); err != nil || n != len(pattern) {
		return fmt.Errorf("initialize shared data: bytes=%d error=%w", n, err)
	}
	message, err := unix.Mmap(fd, 0, int(2*hosted.PageSize), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return fmt.Errorf("map request/reply: %w", err)
	}
	defer func() { _ = unix.Munmap(message) }()

	var ch mappingChannel
	var dead atomic.Bool
	ch.init(
		(*hosted.MappingRequest)(unsafe.Pointer(&message[hosted.MappingRequestOffset])),
		(*hosted.MappingReply)(unsafe.Pointer(&message[hosted.MappingReplyOffset])),
	)

	err = runRustPeer(
		path,
		nil,
		[]*os.File{file}, // The Rust peer receives the memfd as FD 3.
		timeout,
		func() {
			dead.Store(true)
			ch.markDead()
		},
		func(context.Context) error {
			return shimProbeCalls(&ch, &dead)
		},
	)
	if err != nil {
		return err
	}
	page := make([]byte, 4096)
	if n, err := file.ReadAt(page, 8192); err != nil || n != len(page) {
		return fmt.Errorf("read shared result: bytes=%d error=%w", n, err)
	}
	copy(pattern[:8], "SHIMSYNC")
	if !bytes.Equal(page, pattern[:len(page)]) {
		return fmt.Errorf("shared mapping contents differ after Rust validation and write")
	}
	fmt.Println("shared data: Go pattern verified by Rust; Rust SHIMSYNC verified by Go")
	return nil
}
