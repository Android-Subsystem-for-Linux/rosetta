// Package netring defines the single-source binary contract for the cross-process
// shared-memory virtual NIC ring between the engine and container Sentries.
//
// Each ring backs two gVisor sharedmem/pipe queues (s2e: Sentry -> engine,
// e2s: engine -> Sentry) inside one sealed memfd preceded by a 4 KiB control page.
package netring

import (
	"encoding/binary"
	"fmt"
	"sync/atomic"
)

const (
	// Magic identifies an ASL netring control page ("ASLN").
	Magic uint32 = 0x41534C4E
	// Version is the wire contract version.
	Version uint32 = 1

	// ControlSize is the size of Page 0 holding ControlHeader.
	ControlSize uint32 = 4096
	// MinRingSize is the minimum byte capacity of each directional pipe ring.
	MinRingSize uint32 = 128 << 10
	// DefaultRingSize is the default byte capacity per direction (1 MiB, 2 MiB total).
	DefaultRingSize uint32 = 1 << 20
	// MaxFrameBytes bounds a single Ethernet frame (64 KiB GSO + Ethernet/IP/TCP headers).
	MaxFrameBytes uint32 = 65536 + 64
	// GSOMaxSize caps HostGSOSupported payloads so IPv4 TotalLength and IPv6
	// PayloadLength remain <= 65535 bytes.
	GSOMaxSize uint32 = 65000

	// FrameHeaderSize is the byte size of the encoded FrameHeader prefix inside each pipe slot.
	FrameHeaderSize = 8
	// PipeSlotFree is the initial slot-free sentinel required by gVisor sharedmem/pipe
	// at offset 0 of each directional ring before either peer starts pulling.
	PipeSlotFree uint64 = 1 << 63

	// FlagGSOTCPv4 indicates the frame carries an unsegmented IPv4 TCP GSO super-segment.
	FlagGSOTCPv4 uint16 = 1 << 0
	// FlagGSOTCPv6 indicates the frame carries an unsegmented IPv6 TCP GSO super-segment.
	FlagGSOTCPv6 uint16 = 1 << 1
)

// ControlHeader lives at byte offset 0 of the sealed memfd. Atomic fields for
// each direction sit on separate 64-byte cache lines to avoid false sharing.
type ControlHeader struct {
	// Cache line 0 (offset 0): immutable metadata written before sealing.
	Magic     uint32
	Version   uint32
	S2EOffset uint32
	S2ESize   uint32
	E2SOffset uint32
	E2SSize   uint32
	_         [40]byte

	// Cache line 1 (offset 64): Sentry -> Engine direction state.
	S2ENotifyArmed atomic.Uint32
	S2EClosed      atomic.Uint32
	_              [56]byte

	// Cache line 2 (offset 128): Engine -> Sentry direction state.
	E2SNotifyArmed atomic.Uint32
	E2SClosed      atomic.Uint32
	_              [56]byte
}

// FrameHeader prefixes every Ethernet frame stored in a sharedmem/pipe slot.
type FrameHeader struct {
	FrameLen uint32
	GSOSize  uint16
	Flags    uint16
}

// EncodeFrameHeader encodes h into dst (len(dst) >= FrameHeaderSize).
func EncodeFrameHeader(dst []byte, h FrameHeader) {
	binary.LittleEndian.PutUint32(dst[0:4], h.FrameLen)
	binary.LittleEndian.PutUint16(dst[4:6], h.GSOSize)
	binary.LittleEndian.PutUint16(dst[6:8], h.Flags)
}

// DecodeFrameHeader decodes a FrameHeader from src (len(src) >= FrameHeaderSize).
func DecodeFrameHeader(src []byte) FrameHeader {
	return FrameHeader{
		FrameLen: binary.LittleEndian.Uint32(src[0:4]),
		GSOSize:  binary.LittleEndian.Uint16(src[4:6]),
		Flags:    binary.LittleEndian.Uint16(src[6:8]),
	}
}

// ValidateControl verifies that h describes two non-overlapping 8-byte-aligned
// pipe regions fitting within fileSize bytes.
func ValidateControl(h *ControlHeader, fileSize int64) error {
	if h.Magic != Magic {
		return fmt.Errorf("netring: bad magic %#x, want %#x", h.Magic, Magic)
	}
	if h.Version != Version {
		return fmt.Errorf("netring: unsupported version %d, want %d", h.Version, Version)
	}
	if h.S2ESize < MinRingSize || h.E2SSize < MinRingSize {
		return fmt.Errorf("netring: ring sizes (%d, %d) below min %d", h.S2ESize, h.E2SSize, MinRingSize)
	}
	if h.S2ESize%8 != 0 || h.E2SSize%8 != 0 || h.S2EOffset%8 != 0 || h.E2SOffset%8 != 0 {
		return fmt.Errorf("netring: unaligned ring layout s2e=(%d,+%d) e2s=(%d,+%d)", h.S2EOffset, h.S2ESize, h.E2SOffset, h.E2SSize)
	}
	if h.S2EOffset < ControlSize {
		return fmt.Errorf("netring: s2e offset %d overlaps control page %d", h.S2EOffset, ControlSize)
	}
	s2eEnd := uint64(h.S2EOffset) + uint64(h.S2ESize)
	if uint64(h.E2SOffset) < s2eEnd {
		return fmt.Errorf("netring: e2s offset %d overlaps s2e end %d", h.E2SOffset, s2eEnd)
	}
	e2sEnd := uint64(h.E2SOffset) + uint64(h.E2SSize)
	if fileSize < 0 || e2sEnd > uint64(fileSize) {
		return fmt.Errorf("netring: layout end %d exceeds memfd size %d", e2sEnd, fileSize)
	}
	return nil
}
