//go:build arm64

package systrap

import (
	"testing"
	"unsafe"
)

func TestSyscallThreadRustABI(t *testing.T) {
	for _, check := range []struct {
		name string
		got  uintptr
		want uintptr
	}{
		{"request size", unsafe.Sizeof(syscallSentryMessage{}), 64},
		{"request state", unsafe.Offsetof(syscallSentryMessage{}.state), 0},
		{"request number", unsafe.Offsetof(syscallSentryMessage{}.sysno), 8},
		{"request arguments", unsafe.Offsetof(syscallSentryMessage{}.args), 16},
		{"response size", unsafe.Sizeof(syscallStubMessage{}), 8},
	} {
		if check.got != check.want {
			t.Errorf("%s: got %d, want %d", check.name, check.got, check.want)
		}
	}
}
