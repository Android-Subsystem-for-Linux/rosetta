//go:build arm64

// Package hosted defines the single-source shared-memory ABI between the Sentry
// asl platform and the hosted shim executor on ARM64.
//
// All exported structs and constants in this package are emitted into Rust at
// build time by //tools/hosted-abi.
package hosted

import (
	"structs"

	"gvisor.dev/gvisor/pkg/abi/linux"
)

const (
	// GuestPageSize is the fixed 4 KiB guest virtual page size shared by Sentry
	// and executor.
	GuestPageSize uint64 = 4096
	// ProtocolAlign is the 16 KiB host-page alignment for protocol sub-regions
	// so MappingRequest (RO) and MappingReply..ContextSlots (RW) have
	// independent host protections on both 4 KiB and 16 KiB kernels.
	ProtocolAlign uint64 = 16384
	// CacheLineSize isolates producer/consumer atomics across cores.
	CacheLineSize uint64 = 64

	// StubStart is the logical base of the executor-private protocol projection
	// (disjoint from the low guest window).
	StubStart uint64 = 1 << 47

	// Single contiguous protocol allocation layout (total ProtocolBytes = 0x814000).
	MappingRequestOffset uint64 = 0
	MappingReplyOffset   uint64 = ProtocolAlign
	DispatchQueueOffset  uint64 = 2 * ProtocolAlign
	DispatchQueueBytes   uint64 = 9 * GuestPageSize
	ContextSlotsOffset   uint64 = 5 * ProtocolAlign
	ContextSlotStride    uint64 = 2048
	MaxContextSlots      uint32 = 4096
	MaxContexts          uint32 = MaxContextSlots - 1
	ContextSlotsBytes    uint64 = uint64(MaxContextSlots) * ContextSlotStride
	ProtocolBytes        uint64 = ContextSlotsOffset + ContextSlotsBytes
	StubEnd              uint64 = StubStart + ProtocolBytes

	RingIndexShift   uint32 = 32
	InvalidContextID uint32 = 0xFFFF_FFFF
	InvalidThreadID  uint32 = 0xFFFF_FFFF

	// FPStateSize matches gVisor's 16-byte-aligned ARM64 fpu.State (0x210 = 528 B:
	// FPSR 4 B + FPCR 4 B + Q0..Q31 512 B + 8 B alignment padding).
	FPStateSize uint64 = 528
)

// Doorbell bit layout: bit 31 is WaitBit; bits 0..30 encode the 11-state machine.
const (
	DoorbellWaitBit   uint32 = 1 << 31
	DoorbellStateMask uint32 = ^DoorbellWaitBit

	DoorbellIdle                uint32 = 0
	DoorbellRunQueued           uint32 = 1
	DoorbellRunAffineFull       uint32 = 2
	DoorbellRunAffineRet        uint32 = 3
	DoorbellDoneSyscallAffine   uint32 = 4
	DoorbellDoneFaultAffine     uint32 = 5
	DoorbellDetachingSyscall    uint32 = 6
	DoorbellDetachingFault      uint32 = 7
	DoorbellDoneSyscallDetached uint32 = 8
	DoorbellDoneFaultDetached   uint32 = 9
	DoorbellUnexpectedDeath     uint32 = 10
)

// ContextSlot.Flags bits.
const (
	FlagFPDirty     uint32 = 1 << 0
	FlagSampleTicks uint32 = 1 << 1
)

// MappingChannel sequence and flag bits (30-bit monotonic sequence 1..0x3FFF_FFFF).
const (
	MappingSeqMask       uint32 = 0x3FFF_FFFF
	MappingSentryWaiting uint32 = 1 << 30
	MappingDeadBit       uint32 = 1 << 31
)

// MappingRequest occupies Page 0 of the protocol region (Sentry RW, executor RO).
type MappingRequest struct {
	_      structs.HostLayout
	ReqSeq uint32
	_      uint32
	Sysno  uint64
	Args   [6]uint64
}

// MappingReply occupies Page 1 of the protocol region (both sides RW).
type MappingReply struct {
	_      structs.HostLayout
	AckSeq uint32
	_      uint32
	Ret    uint64
}

// DispatchQueue is a cache-line-isolated lock-free ticket ring for detached contexts.
type DispatchQueue struct {
	_ structs.HostLayout

	// Line 0 (Sentry producer + immutable fast-path flag).
	Tail             uint32
	FastPathDisabled uint32
	_                [CacheLineSize - 8]byte

	// Line 1 (executor consumer).
	Head uint32
	_    [CacheLineSize - 4]byte

	// Line 2 (executor sleep count).
	SleepingThreads uint32
	_               [CacheLineSize - 4]byte

	// Line 3 (futex wake sequence).
	WakeSeq uint32
	_       [CacheLineSize - 4]byte

	_    [GuestPageSize - 4*CacheLineSize]byte
	Ring [MaxContextSlots]uint64
}

// ContextSlot is the per-context shared state (2048 B, 64 B cache-line grouped).
type ContextSlot struct {
	_ structs.HostLayout

	// Line 0 (hot doorbell & affine fast-return payload).
	Doorbell     uint32
	Flags        uint32
	Interrupt    uint32
	OwnerTID     uint32
	LastOwnerTID uint32
	_            uint32
	RetVal       uint64
	DoneTicks    uint64
	_            [24]byte

	// Lines 1..5 (general-purpose registers + TLS).
	Regs linux.PtraceRegs
	TLS  uint64
	_    [40]byte

	// Lines 6..8 (fault/signal payload; untouched on syscalls).
	SignalInfo linux.SignalInfo
	SigError   uint64
	_          [56]byte

	// Lines 9..17+ (SIMD/FP state, padded to 2048 B).
	FPState [FPStateSize]byte
	_       [ContextSlotStride - 576 - FPStateSize]byte
}
