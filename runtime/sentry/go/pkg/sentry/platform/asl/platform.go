//go:build arm64

// Package asl implements gVisor's platform.Platform directly on top of the
// hosted shim executor over a single contiguous shared-memory protocol region.
package asl

import (
	"fmt"
	"runtime"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/contracts/abi/go/hosted"
	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/host"
	"golang.org/x/sys/unix"
	pkgcontext "gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/hostmm"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

const maxNativeThreads = 128

// Platform implements platform.Platform for the hosted Android ARM64 executor.
type Platform struct {
	platform.NoCPUPreemptionDetection
	platform.UseHostGlobalMemoryBarrier
	platform.NoCPUNumbers

	host            *hostedhost.Host
	memoryFile      *pgalloc.MemoryFile
	nativeThreads   int
	fpStateLen      int
	threadPriority  int
	disableFastPath bool
	deepSleepTicks  uint64
	handshakeTicks  uint64

	spin       adaptiveSpin
	spinActive atomic.Int32
	spinBudget int32
	waiters    fastWaiterSet
	pool       *executorPool

	onAddressSpaceDied atomic.Pointer[func(platform.AddressSpace)]
}

// New constructs a hosted asl Platform instance.
func New(opts platform.Options, host *hostedhost.Host, nativeThreads int) (*Platform, error) {
	if host == nil || nativeThreads < 1 || nativeThreads > maxNativeThreads {
		return nil, fmt.Errorf("asl: invalid host or nativeThreads=%d", nativeThreads)
	}
	if err := hostarch.CheckHostPageSize(); err != nil {
		return nil, err
	}
	if hostarch.PageSize != uintptr(hosted.GuestPageSize) {
		return nil, fmt.Errorf("asl: guest page size %d does not match protocol guest page size %d", hostarch.PageSize, hosted.GuestPageSize)
	}
	if hostarch.HostPageSize != 4096 && hostarch.HostPageSize != 16384 {
		return nil, fmt.Errorf("asl: unsupported host page size %d (supported: 4096, 16384)", hostarch.HostPageSize)
	}

	// Must configure VA width before any arch.Context64 is constructed.
	// The hosted guest window is capped at 39 bits (512 GiB, matching shim's
	// JumpLayout::GUEST_BITS), so do not scale layout randomization to a 48-bit
	// or 52-bit host TASK_SIZE.
	arch.ConfigureAddressSpace(1 << 39)

	fpSize, _ := cpuid.HostFeatureSet().ExtendedStateSize()
	fpLen := int(fpSize)
	if fpLen <= 0 || uint64(fpLen) > hosted.FPStateSize {
		return nil, fmt.Errorf("asl: unsupported host FP state size %d (max %d)", fpLen, hosted.FPStateSize)
	}

	prio, err := unix.Getpriority(unix.PRIO_PROCESS, 0)
	if err != nil {
		return nil, fmt.Errorf("asl: getpriority: %w", err)
	}
	// Keep guest executor threads at the same nice level as Sentry so EAS does
	// not systematically demote foreground guest workloads onto little cores.
	threadPriority := 20 - prio

	availCPUs := min(runtime.NumCPU(), runtime.GOMAXPROCS(0))
	disableFastPath := opts.DisableFastPath || availCPUs <= 1
	freq := cputicksFreq()
	baseSleepTicks := nsToTicks(deepSleepTimeoutNS, freq)
	deepSleepTicks := baseSleepTicks
	spinBudget := int32(0)
	if disableFastPath {
		deepSleepTicks = 0
	} else {
		// Cap concurrent Sentry spinners on big.LITTLE mobile SoCs: fastWaiterSet
		// lets 1-2 spinners poll up to 64 waiting contexts without saturating big cores.
		spinBudget = int32(min(max(1, availCPUs/4), 2, nativeThreads))
	}

	memoryFile, err := host.NewMemoryFile("asl-memory")
	if err != nil {
		return nil, err
	}
	memBarrier := <-hostmm.Probe(false)

	p := &Platform{
		UseHostGlobalMemoryBarrier: platform.UseHostGlobalMemoryBarrier{MemBarrier: memBarrier},
		host:                       host,
		memoryFile:                 memoryFile,
		nativeThreads:              nativeThreads,
		fpStateLen:                 fpLen,
		threadPriority:             threadPriority,
		disableFastPath:            disableFastPath,
		deepSleepTicks:             deepSleepTicks,
		handshakeTicks:             nsToTicks(handshakeTimeoutNS, freq),
		spinBudget:                 spinBudget,
		pool:                       newExecutorPool(),
	}
	p.spin.init(baseSleepTicks)
	return p, nil
}

// SetAddressSpaceDiedCallback registers a callback invoked when an active
// AddressSpace dies unexpectedly (Binder death), so the runtime can terminate
// guest tasks blocked inside kernel syscalls on that dead AddressSpace.
func (p *Platform) SetAddressSpaceDiedCallback(fn func(platform.AddressSpace)) {
	if fn == nil {
		p.onAddressSpaceDied.Store(nil)
		return
	}
	p.onAddressSpaceDied.Store(&fn)
}

func (p *Platform) addressSpaceDiedCallback() func(platform.AddressSpace) {
	if fn := p.onAddressSpaceDied.Load(); fn != nil {
		return *fn
	}
	return nil
}

func (p *Platform) tryAcquireSpinner() bool {
	if p.spinBudget <= 0 {
		return false
	}
	for {
		cur := p.spinActive.Load()
		if cur >= p.spinBudget {
			return false
		}
		if p.spinActive.CompareAndSwap(cur, cur+1) {
			return true
		}
	}
}

func (p *Platform) releaseSpinner() {
	if p.spinActive.Add(-1) == 0 && p.waiters.hasWaiters() {
		p.waiters.handoffOne()
	}
}

// SupportsAddressSpaceIO implements platform.Platform.SupportsAddressSpaceIO.
func (*Platform) SupportsAddressSpaceIO() bool {
	return false
}

// MinUserAddress implements platform.Platform.MinUserAddress.
func (*Platform) MinUserAddress() hostarch.Addr {
	return platform.SystemMMapMinAddr()
}

// MaxUserAddress implements platform.Platform.MaxUserAddress.
func (p *Platform) MaxUserAddress() hostarch.Addr {
	return hostarch.Addr(p.host.LogicalCapacity())
}

// MapUnit implements platform.Platform.MapUnit.
func (*Platform) MapUnit() uint64 {
	return 0
}

// ConcurrencyCount implements platform.Platform.ConcurrencyCount.
func (p *Platform) ConcurrencyCount() int {
	return p.nativeThreads
}

// SeccompInfo implements platform.Platform.SeccompInfo.
func (*Platform) SeccompInfo() platform.SeccompInfo {
	return platform.StaticSeccompInfo{PlatformName: "asl"}
}

// NewAddressSpace implements platform.Platform.NewAddressSpace.
func (p *Platform) NewAddressSpace(platform.AddressSpaceOptions) (platform.AddressSpace, error) {
	return newAddressSpace(p)
}

// NewContext implements platform.Platform.NewContext.
func (p *Platform) NewContext(pkgcontext.Context) platform.Context {
	c := &Context{
		platform:           p,
		needRestoreFPState: true,
	}
	c.interrupt.Dst = c
	return c
}

// BeginShutdown stops idle caching and synchronously drains already-idle and
// in-flight retiring executors before Kernel.Close.
func (p *Platform) BeginShutdown() {
	p.pool.beginShutdown()
}

// FinishShutdown destroys the private MemoryFile once all references have drained.
func (p *Platform) FinishShutdown() {
	p.pool.finishShutdown(p.memoryFile)
}

// TrimIdle retires all currently idle executors without affecting active ones.
func (p *Platform) TrimIdle() {
	p.pool.trimIdle()
}

// ExecutorUsage returns the current lifecycle phase of every known executor.
func (p *Platform) ExecutorUsage() map[string]hostedpb.ExecutorPhase {
	return p.pool.usage()
}
