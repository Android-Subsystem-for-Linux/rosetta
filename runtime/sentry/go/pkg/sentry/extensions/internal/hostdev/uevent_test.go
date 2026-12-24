//go:build linux || android

package hostdev

import (
	"bytes"
	"encoding/binary"
	"testing"
)

func TestBuildUeventPayloads(t *testing.T) {
	spec := UeventSpec{
		Action:    "add",
		DevPath:   "/devices/virtual/bluetooth/hci0",
		Subsystem: "bluetooth",
		DevType:   "host",
		Seqnum:    7,
		Tags:      []string{"systemd"},
	}

	kMsg := BuildKernelUeventPayload(spec)
	if !bytes.HasPrefix(kMsg, []byte("add@/devices/virtual/bluetooth/hci0\x00")) {
		t.Fatalf("unexpected kernel uevent prefix: %q", kMsg)
	}
	if !bytes.Contains(kMsg, []byte("SUBSYSTEM=bluetooth\x00")) || !bytes.Contains(kMsg, []byte("SEQNUM=7\x00")) {
		t.Fatalf("missing expected kernel uevent fields: %q", kMsg)
	}

	uMsg := BuildUdevUeventPayload(spec)
	if len(uMsg) <= udevMonitorHeaderSize {
		t.Fatalf("udev message too short: %d", len(uMsg))
	}
	if string(uMsg[:8]) != "libudev\x00" {
		t.Fatalf("bad libudev prefix: %q", uMsg[:8])
	}
	if magic := binary.BigEndian.Uint32(uMsg[8:12]); magic != udevMonitorMagic {
		t.Fatalf("magic = %#x, want %#x", magic, udevMonitorMagic)
	}
	// MurmurHash2 (seed=0, m=0x5bd1e995, r=24) golden values matching libudev.
	const (
		wantBluetoothHash = uint32(0xb1f01bbd)
		wantHostHash      = uint32(0x5e9ea728)
	)
	if got := binary.BigEndian.Uint32(uMsg[24:28]); got != wantBluetoothHash {
		t.Fatalf("subsystem hash = %#x, want %#x", got, wantBluetoothHash)
	}
	if got := binary.BigEndian.Uint32(uMsg[28:32]); got != wantHostHash {
		t.Fatalf("devtype hash = %#x, want %#x", got, wantHostHash)
	}
	if !bytes.Contains(uMsg[udevMonitorHeaderSize:], []byte("TAGS=:systemd:\x00")) {
		t.Fatalf("missing udev tags in payload: %q", uMsg[udevMonitorHeaderSize:])
	}
}
