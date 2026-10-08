//go:build arm64

package systrap

import (
	"testing"
	"unsafe"
)

// The Rust executor imports this layout from the matching upstream C source.
func TestContextQueueRustABI(t *testing.T) {
	for _, check := range []struct {
		name string
		got  uintptr
		want uintptr
	}{
		{"size", unsafe.Sizeof(contextQueue{}), 33152},
		{"end", unsafe.Offsetof(contextQueue{}.end), 0},
		{"start", unsafe.Offsetof(contextQueue{}.start), 64},
		{"fastPathDisabled", unsafe.Offsetof(contextQueue{}.fastPathDisabled), 128},
		{"numAwakeContexts", unsafe.Offsetof(contextQueue{}.numAwakeContexts), 132},
		{"numActiveThreads", unsafe.Offsetof(contextQueue{}.numActiveThreads), 192},
		{"numSpinningThreads", unsafe.Offsetof(contextQueue{}.numSpinningThreads), 196},
		{"numThreadsToWakeup", unsafe.Offsetof(contextQueue{}.numThreadsToWakeup), 256},
		{"numActiveContexts", unsafe.Offsetof(contextQueue{}.numActiveContexts), 320},
		{"usedFastPath", unsafe.Offsetof(contextQueue{}.usedFastPath), 324},
		{"ringbuffer", unsafe.Offsetof(contextQueue{}.ringbuffer), 384},
	} {
		if check.got != check.want {
			t.Errorf("%s: got %d, want %d", check.name, check.got, check.want)
		}
	}
}
