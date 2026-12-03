//go:build arm64

package systrap

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
)

func (f *shimQueueFixture) checkEvent(sc *sharedContext, expected shimQueueExpected, round int) error {
	shared := sc.shared
	signal := linux.SIGSYS
	state := sysmsg.ContextStateSyscallTrap
	switch f.event {
	case "interrupt":
		signal, state = linux.SIGCHLD, sysmsg.ContextStateFault
	case "read", "write":
		signal, state = linux.SIGSEGV, sysmsg.ContextStateFault
	}
	if sc.state() != state || shared.Signo != int64(signal) || shared.SignalInfo.Signo != int32(signal) {
		return fmt.Errorf("event %s context %d state/signal differs: state=%v signo=%d siginfo=%+v", f.event, sc.contextID, sc.state(), shared.Signo, shared.SignalInfo)
	}
	if f.event == "read" || f.event == "write" {
		access := hostarch.Read
		if f.event == "write" {
			access = hostarch.Write
		}
		if shared.SignalInfo.Addr() != 0x1f000 || shared.SigError == 0 || sigErrorToAccessType(shared.SigError) != access {
			return fmt.Errorf("event %s context %d address/syndrome/access differs: addr=%#x syndrome=%#x access=%v", f.event, sc.contextID, shared.SignalInfo.Addr(), shared.SigError, sigErrorToAccessType(shared.SigError))
		}
		// No same-thread native oracle is present in this interoperation test.
		// Preserve the observed errno/code instead of claiming byte equivalence.
		fmt.Printf("fault event=%s round=%d context=%d pc=%#x address=%#x errno=%d code=%d syndrome=%#x access=%v siginfo=%+v\n", f.event, round, sc.contextID, shared.Regs.Pc, shared.SignalInfo.Addr(), shared.SignalInfo.Errno, shared.SignalInfo.Code, shared.SigError, sigErrorToAccessType(shared.SigError), shared.SignalInfo)
	} else if shared.SigError != 0 {
		return fmt.Errorf("event %s context %d unexpected syndrome %#x", f.event, sc.contextID, shared.SigError)
	}
	if f.event == "syscall" {
		info := &shared.SignalInfo
		if info.CallAddr() != expected.regs.Pc || info.Syscall() != int32(expected.regs.Regs[8]) || info.Arch() != linux.AUDIT_ARCH_AARCH64 || info.Code != linux.SYS_SECCOMP || info.Errno != 0 {
			return fmt.Errorf("context %d round %d SIGSYS union/header differs: call_addr=%#x syscall=%d arch=%#x code=%d errno=%d", sc.contextID, round, info.CallAddr(), info.Syscall(), info.Arch(), info.Code, info.Errno)
		}
		adjusted := arch.Registers{PtraceRegs: shared.Regs}
		updateSyscallRegs(&adjusted, sc.state())
		if adjusted.PtraceRegs != expected.regs {
			return fmt.Errorf("context %d round %d actual Go updateSyscallRegs changed a translated syscall PC", sc.contextID, round)
		}
	} else if f.event == "interrupt" && (shared.SignalInfo.Code != 0 || shared.SignalInfo.Errno != 0) {
		return fmt.Errorf("context %d round %d software interrupt header differs: code=%d errno=%d", sc.contextID, round, shared.SignalInfo.Code, shared.SignalInfo.Errno)
	}
	return nil
}
