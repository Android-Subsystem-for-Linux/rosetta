//go:build arm64

// This test-only source is injected into the existing systrap package by Go's
// build overlay. The production package and its syscall protocol stay unchanged.
package systrap

import (
	"bufio"
	"bytes"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"time"
	"unsafe"

	"golang.org/x/sys/unix"
)

// ShimProbeRun drives the actual syscallThread.syscall implementation against
// the Rust test peer, including the existing hosted waitSyscall cancellation.
func ShimProbeRun(path string, timeout time.Duration) error {
	if timeout <= 0 {
		return fmt.Errorf("timeout must be positive")
	}
	fd, err := unix.MemfdCreate("shim-syscall-peer", unix.MFD_CLOEXEC)
	if err != nil {
		return fmt.Errorf("memfd: %w", err)
	}
	file := os.NewFile(uintptr(fd), "shim-syscall-peer")
	defer file.Close()
	if err := file.Truncate(16384); err != nil {
		return err
	}
	pattern := make([]byte, 8192)
	for index := range pattern {
		pattern[index] = byte(index*37 + 11)
	}
	if n, err := file.WriteAt(pattern, 8192); err != nil || n != len(pattern) {
		return fmt.Errorf("initialize shared data: bytes=%d error=%v", n, err)
	}
	message, err := unix.Mmap(fd, 0, int(syscallThreadMessageSize), unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		return fmt.Errorf("map request/reply: %w", err)
	}
	defer unix.Munmap(message)
	s := &subprocess{}
	h := &stubSession{subprocess: s}
	s.host = h
	t := &syscallThread{subproc: s}
	s.syscallThread = t
	t.initRequestReplyAddresses(uintptr(unsafe.Pointer(&message[0])))

	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	command := exec.CommandContext(ctx, path)
	command.ExtraFiles = []*os.File{file} // The Rust peer receives the memfd as FD 3.
	command.Stderr = os.Stderr
	input, err := command.StdinPipe()
	if err != nil {
		return err
	}
	defer input.Close()
	reader, writer, err := os.Pipe()
	if err != nil {
		return err
	}
	defer reader.Close()
	command.Stdout = writer
	if err := command.Start(); err != nil {
		writer.Close()
		return fmt.Errorf("start Rust peer: %w", err)
	}
	writer.Close()
	exited := make(chan error, 1)
	go func() {
		err := command.Wait()
		// Cancellation follows confirmed process exit. It does not pretend a
		// stopped transport or an arbitrary futex wake is a valid syscall reply.
		h.markDead()
		exited <- err
	}()
	waited := false
	defer func() {
		if !waited {
			cancel()
			<-exited
		}
	}()
	output := bufio.NewReader(reader)
	line, err := output.ReadString('\n')
	if err != nil || line != "READY\n" {
		return fmt.Errorf("Rust peer readiness: line=%q error=%v", line, err)
	}
	if err := shimProbeCalls(t); err != nil {
		return err
	}
	if err := input.Close(); err != nil {
		return fmt.Errorf("stop Rust peer: %w", err)
	}
	// Drain the test peer's diagnostics while its local stop and join finish.
	if _, err := io.Copy(os.Stdout, output); err != nil {
		return fmt.Errorf("read Rust peer completion: %w", err)
	}
	err = <-exited
	waited = true
	if ctx.Err() != nil {
		return fmt.Errorf("syscall peer deadline: %w", ctx.Err())
	}
	if err != nil {
		return fmt.Errorf("Rust peer exited: %w", err)
	}
	page := make([]byte, 4096)
	if n, err := file.ReadAt(page, 8192); err != nil || n != len(page) {
		return fmt.Errorf("read shared result: bytes=%d error=%v", n, err)
	}
	copy(pattern[:8], "SHIMSYNC")
	if !bytes.Equal(page, pattern[:len(page)]) {
		return fmt.Errorf("shared mapping contents differ after Rust validation and write")
	}
	fmt.Println("shared data: Go pattern verified by Rust; Rust SHIMSYNC verified by Go")
	return nil
}
