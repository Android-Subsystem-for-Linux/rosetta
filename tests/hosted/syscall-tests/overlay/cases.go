//go:build arm64

package asl

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/arch"
)

func shimProbeCall(ch *mappingChannel, dead *atomic.Bool, name string, number uintptr, want uintptr, wantErr unix.Errno, values ...uintptr) error {
	args := make([]arch.SyscallArgument, len(values))
	for index, value := range values {
		args[index] = arch.SyscallArgument{Value: value}
	}
	value, err := ch.call(dead, number, args...)
	if wantErr == 0 && (err != nil || value != want) || wantErr != 0 && !errors.Is(err, wantErr) {
		return fmt.Errorf("%s: returned (%#x, %w), want (%#x, %s)", name, value, err, want, wantErr.Error())
	}
	record := struct {
		Name   string     `json:"name"`
		Number uintptr    `json:"number"`
		Args   []uintptr  `json:"args"`
		Value  uintptr    `json:"value"`
		Errno  unix.Errno `json:"errno"`
	}{name, number, values, value, wantErr}
	return json.NewEncoder(os.Stdout).Encode(record)
}

func shimProbeCalls(ch *mappingChannel, dead *atomic.Bool) error {
	type call struct {
		name   string
		number uintptr
		want   uintptr
		errno  unix.Errno
		args   []uintptr
	}
	membarrier, _, errno := unix.Syscall(unix.SYS_MEMBARRIER, 0, 0, 0)
	if errno != 0 {
		return fmt.Errorf("native membarrier query: %w", errno)
	}
	const (
		align      = uintptr(hosted.ProtocolAlign)
		dataOffset = uintptr(2 * hosted.ProtocolAlign)
	)
	calls := []call{
		{"anonymous mmap", unix.SYS_MMAP, align, 0, []uintptr{align, 2 * align, unix.PROT_READ | unix.PROT_WRITE, unix.MAP_PRIVATE | unix.MAP_ANONYMOUS | unix.MAP_FIXED, ^uintptr(0), 0}},
		{"anonymous protect read", unix.SYS_MPROTECT, 0, 0, []uintptr{align, 2 * align, unix.PROT_READ}},
		{"anonymous protect upgrade rejected", unix.SYS_MPROTECT, 0, unix.EACCES, []uintptr{align, 2 * align, unix.PROT_READ | unix.PROT_WRITE}},
		{"anonymous protect none rejected", unix.SYS_MPROTECT, 0, unix.EINVAL, []uintptr{align, 2 * align, unix.PROT_NONE}},
		{"anonymous unmap", unix.SYS_MUNMAP, 0, 0, []uintptr{align, 2 * align}},
		{"shared mmap", unix.SYS_MMAP, align, 0, []uintptr{align, 2 * align, unix.PROT_READ | unix.PROT_WRITE, unix.MAP_SHARED | unix.MAP_FIXED, 10, dataOffset}},
		{"shared protect read", unix.SYS_MPROTECT, 0, 0, []uintptr{align, align, unix.PROT_READ}},
		{"shared protect upgrade rejected", unix.SYS_MPROTECT, 0, unix.EACCES, []uintptr{align, align, unix.PROT_READ | unix.PROT_WRITE}},
		{"shared protect none rejected", unix.SYS_MPROTECT, 0, unix.EINVAL, []uintptr{align, align, unix.PROT_NONE}},
		{"shared remap write", unix.SYS_MMAP, align, 0, []uintptr{align, align, unix.PROT_READ | unix.PROT_WRITE, unix.MAP_SHARED | unix.MAP_FIXED, 10, dataOffset}},
		{"shared partial unmap", unix.SYS_MUNMAP, 0, 0, []uintptr{2 * align, align}},
		{"unregistered source fd", unix.SYS_MMAP, 0, unix.EBADF, []uintptr{2 * align, align, unix.PROT_READ, unix.MAP_SHARED | unix.MAP_FIXED, 999, dataOffset}},
		{"unsupported syscall", ^uintptr(0), 0, unix.ENOSYS, nil},
		{"membarrier query", unix.SYS_MEMBARRIER, membarrier, 0, nil},
		{"membarrier invalid flags", unix.SYS_MEMBARRIER, 0, unix.EINVAL, []uintptr{0, 1}},
		{"protect unmapped skips holes", unix.SYS_MPROTECT, 0, 0, []uintptr{2 * align, align, unix.PROT_READ}},
		{"unmap unmapped", unix.SYS_MUNMAP, 0, 0, []uintptr{2 * align, align}},
	}
	for _, call := range calls {
		if err := shimProbeCall(ch, dead, call.name, call.number, call.want, call.errno, call.args...); err != nil {
			return err
		}
	}
	return nil
}
