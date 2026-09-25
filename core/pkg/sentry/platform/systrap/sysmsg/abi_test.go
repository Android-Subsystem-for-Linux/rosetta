//go:build arm64

package sysmsg

import (
	"testing"
	"unsafe"
)

// These values are also asserted by bindgen against the release's sysmsg.h.
// A change to either side must be reviewed before sharing memory with Rust.
func TestUpstreamArm64ABI(t *testing.T) {
	for _, check := range []struct {
		name string
		got  uintptr
		want uintptr
	}{
		{"Msg size", unsafe.Sizeof(Msg{}), 88},
		{"Msg Context", unsafe.Offsetof(Msg{}.Context), 48},
		{"ThreadContext size", unsafe.Sizeof(ThreadContext{}), 4064},
		{"ThreadContext Regs", unsafe.Offsetof(ThreadContext{}.Regs), 3592},
		{"ThreadContext SignalInfo", unsafe.Offsetof(ThreadContext{}.SignalInfo), 3864},
		{"ThreadContext State", unsafe.Offsetof(ThreadContext{}.State), 4000},
		{"ThreadContext TLS", unsafe.Offsetof(ThreadContext{}.TLS), 4040},
	} {
		if check.got != check.want {
			t.Errorf("%s: got %d, want %d", check.name, check.got, check.want)
		}
	}
	if ContextStateSyscall != 1 || ContextStateFault != 2 || ThreadStateInitializing != 4 {
		t.Fatal("upstream sysmsg state values changed")
	}
}
