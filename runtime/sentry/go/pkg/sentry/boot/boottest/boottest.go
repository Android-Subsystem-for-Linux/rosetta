//go:build linux || android

// Package boottest provides test-only gVisor platform and ioctl stubs shared
// by boot tests and cross-domain integration tests.
package boottest

import (
	"fmt"
	"os"
	"testing"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

// StubPlatform implements platform.Platform for tests that do not execute guest code.
type StubPlatform struct {
	platform.NoCPUPreemptionDetection
	platform.NoCPUNumbers
	Name       string
	MaxUserEnd hostarch.Addr
}

func (StubPlatform) SupportsAddressSpaceIO() bool  { return false }
func (StubPlatform) HaveGlobalMemoryBarrier() bool { return false }
func (StubPlatform) GlobalMemoryBarrier() error {
	return fmt.Errorf("probe platform has no global memory barrier")
}
func (StubPlatform) MapUnit() uint64               { return 0 }
func (StubPlatform) MinUserAddress() hostarch.Addr { return 0x10000 }
func (p StubPlatform) MaxUserAddress() hostarch.Addr {
	if p.MaxUserEnd != 0 {
		return p.MaxUserEnd
	}
	return 0x4000000000
}
func (StubPlatform) NewAddressSpace(platform.AddressSpaceOptions) (platform.AddressSpace, error) {
	return nil, fmt.Errorf("probe platform does not execute guest code")
}
func (StubPlatform) NewContext(context.Context) platform.Context { return StubContext{} }
func (p StubPlatform) SeccompInfo() platform.SeccompInfo {
	name := p.Name
	if name == "" {
		name = "stub-probe"
	}
	return platform.StaticSeccompInfo{PlatformName: name}
}
func (StubPlatform) ConcurrencyCount() int { return 1 }

// StubContext implements platform.Context for tests that do not execute guest code.
type StubContext struct {
	platform.NoCPUNumbers
}

func (StubContext) Switch(context.Context, platform.MemoryManager, *arch.Context64, int32) (*linux.SignalInfo, hostarch.AccessType, error) {
	return nil, hostarch.NoAccess, platform.ErrContextInterrupt
}
func (StubContext) PullFullState(platform.AddressSpace, *arch.Context64) error { return nil }
func (StubContext) FullStateChanged()                                          {}
func (StubContext) Interrupt()                                                 {}
func (StubContext) Preempt()                                                   {}
func (StubContext) Release()                                                   {}
func (StubContext) PrepareSleep()                                              {}
func (StubContext) PrepareUninterruptibleSleep()                               {}
func (StubContext) PrepareStop()                                               {}
func (StubContext) PrepareExecve()                                             {}
func (StubContext) PrepareExit()                                               {}

// ShortTempDir creates a short temporary directory suitable for AF_UNIX socket
// paths so Android sandboxes stay below UNIX_PATH_MAX (108).
func ShortTempDir(t testing.TB) string {
	t.Helper()
	dir, err := os.MkdirTemp("", "d")
	if err != nil {
		t.Fatalf("ShortTempDir: %v", err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	return dir
}

// InvokeIoctl dispatches an ioctl against fd using cmd and user pointer addr.
func InvokeIoctl(ctx context.Context, fd *vfs.FileDescription, io usermem.IO, cmd uint32, addr hostarch.Addr) error {
	var args arch.SyscallArguments
	args[1].Value = uintptr(cmd)
	args[2].Value = uintptr(addr)
	_, err := fd.Ioctl(ctx, io, 0, args)
	return err
}
