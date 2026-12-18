package netring

import (
	"testing"
	"unsafe"
)

func TestControlHeaderLayout(t *testing.T) {
	var h ControlHeader
	if got := unsafe.Sizeof(h); got != 192 {
		t.Fatalf("sizeof(ControlHeader) = %d, want 192", got)
	}
	if got := unsafe.Offsetof(h.S2ENotifyArmed); got != 64 {
		t.Fatalf("offsetof(S2ENotifyArmed) = %d, want 64", got)
	}
	if got := unsafe.Offsetof(h.E2SNotifyArmed); got != 128 {
		t.Fatalf("offsetof(E2SNotifyArmed) = %d, want 128", got)
	}
	if unsafe.Sizeof(h) > uintptr(ControlSize) {
		t.Fatalf("ControlHeader exceeds ControlSize")
	}
}

func TestFrameHeaderRoundTripAndValidateControl(t *testing.T) {
	want := FrameHeader{FrameLen: 64014, GSOSize: 1448, Flags: FlagGSOTCPv4}
	var buf [FrameHeaderSize]byte
	EncodeFrameHeader(buf[:], want)
	if got := DecodeFrameHeader(buf[:]); got != want {
		t.Fatalf("DecodeFrameHeader = %+v, want %+v", got, want)
	}

	h := ControlHeader{
		Magic:     Magic,
		Version:   Version,
		S2EOffset: ControlSize,
		S2ESize:   DefaultRingSize,
		E2SOffset: ControlSize + DefaultRingSize,
		E2SSize:   DefaultRingSize,
	}
	total := int64(ControlSize) + 2*int64(DefaultRingSize)
	if err := ValidateControl(&h, total); err != nil {
		t.Fatalf("ValidateControl valid: %v", err)
	}
	if err := ValidateControl(&h, total-1); err == nil {
		t.Fatal("ValidateControl accepted truncated memfd")
	}
	h.Version = 2
	if err := ValidateControl(&h, total); err == nil {
		t.Fatal("ValidateControl accepted unknown version")
	}
}
