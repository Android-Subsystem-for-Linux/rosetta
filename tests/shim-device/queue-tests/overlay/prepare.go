//go:build arm64

package asl

import (
	"sync/atomic"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/arch"
)

const shimQueueSentinelSigno = int32(0x13572468)

type shimQueueExpected struct {
	regs linux.PtraceRegs
	fp   [hosted.FPStateSize]byte
	tls  uint64
}

func (f *shimQueueFixture) prepare(round int, reuse string) (*contextSlot, shimQueueExpected) {
	id := uint32(round % int(hosted.MaxContexts))
	if reuse == "state" || reuse == "affine" {
		id = 0
	}
	raw := &f.as.slots[id]
	if (reuse == "released" && round < int(hosted.MaxContexts)) || round == 0 {
		atomic.StoreUint32(&raw.Doorbell, hosted.DoorbellIdle)
		atomic.StoreUint32(&raw.OwnerTID, hosted.InvalidThreadID)
		atomic.StoreUint32(&raw.LastOwnerTID, hosted.InvalidThreadID)
		atomic.StoreUint32(&raw.Interrupt, 0)
	}
	for index := range raw.Regs.Regs {
		raw.Regs.Regs[index] = 0x1020304050607000 + uint64(round*31+index)
	}
	if f.event == "read" || f.event == "write" {
		raw.Regs.Regs[1] = 0x1f000
	}
	if f.event == "syscall" && round%8 == 0 {
		raw.Regs.Regs[0] = 0x12345678fffffdff - raw.Regs.Regs[1]
	}
	raw.Regs.Sp, raw.Regs.Pc, raw.Regs.Pstate = shimQueueSP, shimQueuePC, 0xb0001000
	raw.TLS = 0x18000 + uint64(round%16)*8
	fp := arch.FpsimdContext{Fpsr: 0x08000000, Fpcr: uint32(round&1) << 22}
	for index := range fp.Vregs {
		fp.Vregs[index] = 0xfedcba9876543200 + uint64(round*64+index)
	}
	serialized := make([]byte, fp.SizeBytes())
	fp.MarshalBytes(serialized)
	copy(raw.FPState[:], serialized[unsafe.Offsetof(fp.Fpsr):])

	atomic.StoreUint32(&raw.Flags, hosted.FlagFPDirty|hosted.FlagSampleTicks)
	atomic.StoreUint64(&raw.DoneTicks, 0)
	raw.SignalInfo = linux.SignalInfo{Signo: shimQueueSentinelSigno}
	raw.SigError = 0

	expected := shimQueueExpected{regs: raw.Regs, fp: raw.FPState, tls: raw.TLS}
	if f.event != "interrupt" {
		expected.regs.Regs[0] += expected.regs.Regs[1]
		expected.regs.Regs[16] ^= expected.regs.Regs[17]
		expected.regs.Regs[2] = raw.TLS
		expected.regs.Pc += uint64(len(f.code) * 4)
		if f.event != "syscall" {
			expected.regs.Pc -= 4
		}
	}
	return &contextSlot{as: f.as, raw: raw, cid: id}, expected
}
