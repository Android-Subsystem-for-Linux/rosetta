//go:build arm64

package hosted

import (
	"testing"
	"unsafe"
)

func TestWireLayout(t *testing.T) {
	if got := uint64(unsafe.Sizeof(MappingRequest{})); got > ProtocolAlign {
		t.Fatalf("MappingRequest size %d exceeds protocol alignment %d", got, ProtocolAlign)
	}
	if got := uint64(unsafe.Sizeof(MappingReply{})); got > ProtocolAlign {
		t.Fatalf("MappingReply size %d exceeds protocol alignment %d", got, ProtocolAlign)
	}
	if got := uint64(unsafe.Sizeof(DispatchQueue{})); got != DispatchQueueBytes {
		t.Fatalf("DispatchQueue size = %d, want %d", got, DispatchQueueBytes)
	}
	if DispatchQueueOffset+DispatchQueueBytes > ContextSlotsOffset {
		t.Fatalf("DispatchQueue [%#x, %#x) overlaps ContextSlotsOffset %#x",
			DispatchQueueOffset, DispatchQueueOffset+DispatchQueueBytes, ContextSlotsOffset)
	}
	if got := uint64(unsafe.Sizeof(ContextSlot{})); got != ContextSlotStride {
		t.Fatalf("ContextSlot size = %d, want %d", got, ContextSlotStride)
	}
	if ProtocolBytes != 0x814000 {
		t.Fatalf("ProtocolBytes = %#x, want 0x814000", ProtocolBytes)
	}
	for _, tc := range []struct {
		name string
		val  uint64
	}{
		{"MappingReplyOffset", MappingReplyOffset},
		{"DispatchQueueOffset", DispatchQueueOffset},
		{"ContextSlotsOffset", ContextSlotsOffset},
		{"ProtocolBytes", ProtocolBytes},
		{"StubStart", StubStart},
		{"StubEnd", StubEnd},
	} {
		if tc.val%ProtocolAlign != 0 {
			t.Fatalf("%s = %#x is not aligned to ProtocolAlign %#x", tc.name, tc.val, ProtocolAlign)
		}
	}

	var q DispatchQueue
	checks := []struct {
		name string
		got  uintptr
		want uintptr
	}{
		{"DispatchQueue.Tail", unsafe.Offsetof(q.Tail), 0},
		{"DispatchQueue.FastPathDisabled", unsafe.Offsetof(q.FastPathDisabled), 4},
		{"DispatchQueue.Head", unsafe.Offsetof(q.Head), 64},
		{"DispatchQueue.SleepingThreads", unsafe.Offsetof(q.SleepingThreads), 128},
		{"DispatchQueue.WakeSeq", unsafe.Offsetof(q.WakeSeq), 192},
		{"DispatchQueue.Ring", unsafe.Offsetof(q.Ring), 4096},
	}
	var s ContextSlot
	checks = append(checks,
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.Doorbell", unsafe.Offsetof(s.Doorbell), 0},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.Flags", unsafe.Offsetof(s.Flags), 4},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.Interrupt", unsafe.Offsetof(s.Interrupt), 8},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.OwnerTID", unsafe.Offsetof(s.OwnerTID), 12},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.LastOwnerTID", unsafe.Offsetof(s.LastOwnerTID), 16},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.RetVal", unsafe.Offsetof(s.RetVal), 24},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.DoneTicks", unsafe.Offsetof(s.DoneTicks), 32},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.Regs", unsafe.Offsetof(s.Regs), 64},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.TLS", unsafe.Offsetof(s.TLS), 336},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.SignalInfo", unsafe.Offsetof(s.SignalInfo), 384},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.SigError", unsafe.Offsetof(s.SigError), 512},
		struct {
			name string
			got  uintptr
			want uintptr
		}{"ContextSlot.FPState", unsafe.Offsetof(s.FPState), 576},
	)
	for _, c := range checks {
		if c.got != c.want {
			t.Errorf("%s offset = %d, want %d", c.name, c.got, c.want)
		}
	}
}
