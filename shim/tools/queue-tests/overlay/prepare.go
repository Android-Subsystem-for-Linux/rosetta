//go:build arm64

package systrap

import (
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/arch"
)

type shimQueueExpected struct {
	regs linux.PtraceRegs
	fp   [sysmsg.MaxFPStateLen]byte
	tls  uint64
}

func (f *shimQueueFixture) prepare(round int, reuse string) (*sharedContext, shimQueueExpected) {
	id := uint32(round % maxGuestContexts)
	if reuse == "state" {
		id = 0
	}
	shared := f.process.getThreadContextFromID(uint64(id))
	if (reuse == "released" && round < maxGuestContexts) || round == 0 {
		shared.Init(invalidThreadID)
		shared.LastThreadID = invalidThreadID
	}
	// Reuse changes Sentry payload, leaving the previous owner's ThreadID
	// untouched. Clearing the struct here would conceal completion races.
	for index := range shared.Regs.Regs {
		shared.Regs.Regs[index] = 0x1020304050607000 + uint64(round*31+index)
	}
	if f.event == "read" || f.event == "write" {
		shared.Regs.Regs[1] = 0x1f000
	}
	if f.event == "syscall" && round%8 == 0 {
		shared.Regs.Regs[0] = 0x12345678fffffdff - shared.Regs.Regs[1]
	}
	shared.Regs.Sp, shared.Regs.Pc, shared.Regs.Pstate = shimQueueSP, shimQueuePC, 0xb0001000
	shared.TLS = 0x18000 + uint64(round%16)*8
	for index := range shared.FPState {
		shared.FPState[index] = byte(index*37 + round*11)
	}
	// The upstream ARM64 stub omits the actual FpsimdContext head.
	fp := arch.FpsimdContext{Fpsr: 0x08000000, Fpcr: uint32(round&1) << 22}
	for index := range fp.Vregs {
		fp.Vregs[index] = 0xfedcba9876543200 + uint64(round*64+index)
	}
	serialized := make([]byte, fp.SizeBytes())
	fp.MarshalBytes(serialized)
	copy(shared.FPState[:], serialized[unsafe.Offsetof(fp.Fpsr):])
	expected := shimQueueExpected{regs: shared.Regs, fp: shared.FPState, tls: shared.TLS}
	if f.event != "interrupt" {
		expected.regs.Regs[0] += expected.regs.Regs[1]
		expected.regs.Regs[16] ^= expected.regs.Regs[17]
		expected.regs.Regs[2] = shared.TLS
		expected.regs.Pc += uint64(len(f.code) * 4)
		if f.event != "syscall" {
			expected.regs.Pc -= 4
		}
	}
	return &sharedContext{subprocess: f.process, contextID: id, shared: shared}, expected
}
