//go:build arm64

package asl

import (
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"sync/atomic"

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
	calls := []call{
		{"anonymous mmap", unix.SYS_MMAP, 0x1000, 0, []uintptr{0x1000, 8192, unix.PROT_READ | unix.PROT_WRITE, unix.MAP_PRIVATE | unix.MAP_ANONYMOUS | unix.MAP_FIXED, ^uintptr(0), 0}},
		{"anonymous protect read", unix.SYS_MPROTECT, 0, 0, []uintptr{0x1000, 8192, unix.PROT_READ}},
		{"anonymous protect write", unix.SYS_MPROTECT, 0, 0, []uintptr{0x1000, 8192, unix.PROT_READ | unix.PROT_WRITE}},
		{"anonymous unmap", unix.SYS_MUNMAP, 0, 0, []uintptr{0x1000, 8192}},
		{"shared mmap", unix.SYS_MMAP, 0x4000, 0, []uintptr{0x4000, 8192, unix.PROT_READ | unix.PROT_WRITE, unix.MAP_SHARED | unix.MAP_FIXED, 10, 8192}},
		{"shared protect read", unix.SYS_MPROTECT, 0, 0, []uintptr{0x4000, 4096, unix.PROT_READ}},
		{"shared protect write", unix.SYS_MPROTECT, 0, 0, []uintptr{0x4000, 4096, unix.PROT_READ | unix.PROT_WRITE}},
		{"shared partial unmap", unix.SYS_MUNMAP, 0, 0, []uintptr{0x5000, 4096}},
		{"unregistered source fd", unix.SYS_MMAP, 0, unix.EBADF, []uintptr{0x8000, 4096, unix.PROT_READ, unix.MAP_SHARED | unix.MAP_FIXED, 999, 8192}},
		{"unsupported syscall", ^uintptr(0), 0, unix.ENOSYS, nil},
		{"membarrier query", unix.SYS_MEMBARRIER, membarrier, 0, nil},
		{"membarrier invalid flags", unix.SYS_MEMBARRIER, 0, unix.EINVAL, []uintptr{0, 1}},
		{"protect unmapped", unix.SYS_MPROTECT, 0, unix.ENOMEM, []uintptr{0x8000, 4096, unix.PROT_READ}},
		{"unmap unmapped", unix.SYS_MUNMAP, 0, 0, []uintptr{0x8000, 4096}},
	}
	for _, call := range calls {
		if err := shimProbeCall(ch, dead, call.name, call.number, call.want, call.errno, call.args...); err != nil {
			return err
		}
	}
	return nil
}
