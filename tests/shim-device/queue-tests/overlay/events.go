//go:build arm64

package asl

import (
	"fmt"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/hostarch"
)

func (f *shimQueueFixture) checkEvent(sc *contextSlot, state uint32, _ shimQueueExpected, round int) error {
	raw := sc.raw
	switch f.event {
	case "syscall":
		switch state {
		case hosted.DoorbellDoneSyscallDetached, hosted.DoorbellDoneSyscallAffine, hosted.DoorbellDetachingSyscall:
		default:
			return fmt.Errorf("event syscall context %d round %d unexpected doorbell state %d", sc.cid, round, state)
		}
		if f.reuse != "affine" && state != hosted.DoorbellDoneSyscallDetached {
			return fmt.Errorf("event syscall detached mode got state %d", state)
		}
		// Syscall fast path does not touch SignalInfo or SigError.
		if raw.SignalInfo.Signo != shimQueueSentinelSigno || raw.SigError != 0 {
			return fmt.Errorf("context %d round %d syscall clobbered SignalInfo=%+v SigError=%#x", sc.cid, round, raw.SignalInfo, raw.SigError)
		}
		return nil
	case "interrupt":
		switch state {
		case hosted.DoorbellDoneFaultDetached, hosted.DoorbellDoneFaultAffine, hosted.DoorbellDetachingFault:
		default:
			return fmt.Errorf("event interrupt context %d round %d unexpected doorbell state %d", sc.cid, round, state)
		}
		if raw.SignalInfo.Signo != int32(linux.SIGCHLD) || raw.SignalInfo.Code != 0 || raw.SignalInfo.Errno != 0 || raw.SigError != 0 {
			return fmt.Errorf("context %d round %d software interrupt header differs: siginfo=%+v sigerr=%#x", sc.cid, round, raw.SignalInfo, raw.SigError)
		}
		return nil
	case "read", "write":
		switch state {
		case hosted.DoorbellDoneFaultDetached, hosted.DoorbellDoneFaultAffine, hosted.DoorbellDetachingFault:
		default:
			return fmt.Errorf("event %s context %d round %d unexpected doorbell state %d", f.event, sc.cid, round, state)
		}
		if raw.SignalInfo.Signo != int32(linux.SIGSEGV) {
			return fmt.Errorf("event %s context %d round %d unexpected signo %d", f.event, sc.cid, round, raw.SignalInfo.Signo)
		}
		access := hostarch.Read
		if f.event == "write" {
			access = hostarch.Write
		}
		if raw.SignalInfo.Addr() != 0x1f000 || raw.SigError == 0 || hostarch.ESRAccessType(raw.SigError) != access {
			return fmt.Errorf("event %s context %d address/syndrome/access differs: addr=%#x syndrome=%#x access=%v", f.event, sc.cid, raw.SignalInfo.Addr(), raw.SigError, hostarch.ESRAccessType(raw.SigError))
		}
		fmt.Printf("fault event=%s round=%d context=%d pc=%#x address=%#x errno=%d code=%d syndrome=%#x access=%v siginfo=%+v\n", f.event, round, sc.cid, raw.Regs.Pc, raw.SignalInfo.Addr(), raw.SignalInfo.Errno, raw.SignalInfo.Code, raw.SigError, hostarch.ESRAccessType(raw.SigError), raw.SignalInfo)
		return nil
	default:
		return fmt.Errorf("unknown event %q", f.event)
	}
}
