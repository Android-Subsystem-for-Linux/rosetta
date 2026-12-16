//go:build arm64

package asl

import (
	"bufio"
	"bytes"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"sync/atomic"
	"time"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/asl/wire"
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
	message, err := unix.Mmap(fd, 0, int(2*wire.PageSize), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return fmt.Errorf("map request/reply: %w", err)
	}
	defer func() { _ = unix.Munmap(message) }()

	var ch mappingChannel
	var dead atomic.Bool
	ch.init(
		(*wire.MappingRequest)(unsafe.Pointer(&message[wire.MappingRequestOffset])),
		(*wire.MappingReply)(unsafe.Pointer(&message[wire.MappingReplyOffset])),
	)

	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	command := exec.CommandContext(ctx, path)
	command.ExtraFiles = []*os.File{file} // The Rust peer receives the memfd as FD 3.
	command.Stderr = os.Stderr
	input, err := command.StdinPipe()
	if err != nil {
		return err
	}
	defer func() { _ = input.Close() }()
	reader, writer, err := os.Pipe()
	if err != nil {
		return err
	}
	defer func() { _ = reader.Close() }()
	command.Stdout = writer
	if err := command.Start(); err != nil {
		_ = writer.Close()
		return fmt.Errorf("start Rust peer: %w", err)
	}
	_ = writer.Close()
	exited := make(chan error, 1)
	go func() {
		err := command.Wait()
		dead.Store(true)
		ch.markDead()
		exited <- err
	}()
	waited := false
	defer func() {
		if !waited {
			cancel()
			<-exited //nolint:errcheck // cleanup drain after context cancel
		}
	}()
	output := bufio.NewReader(reader)
	line, err := output.ReadString('\n')
	if err != nil || line != "READY\n" {
		return fmt.Errorf("rust peer readiness: line=%q error=%w", line, err)
	}
	if err := shimProbeCalls(&ch, &dead); err != nil {
		return err
	}
	if err := input.Close(); err != nil {
		return fmt.Errorf("stop Rust peer: %w", err)
	}
	if _, err := io.Copy(os.Stdout, output); err != nil {
		return fmt.Errorf("read Rust peer completion: %w", err)
	}
	err = <-exited
	waited = true
	if ctx.Err() != nil {
		return fmt.Errorf("syscall peer deadline: %w", ctx.Err())
	}
	if err != nil {
		return fmt.Errorf("rust peer exited: %w", err)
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
