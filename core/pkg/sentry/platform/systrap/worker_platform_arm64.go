//go:build (android || linux) && arm64

package systrap

import (
	"context"
	"fmt"
	"os"

	workerhost "github.com/LukeXeon/rosetta/core/pkg/workers/host"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/hostmm"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

// rzvLog 与 worker 侧 bootlog 共用 CLOCK_MONOTONIC 毫秒,跨进程可对齐。
// 输出走 stderr(应用内经 GoLog 进 logcat)。
func rzvLog(stage string) {
	var ts unix.Timespec
	_ = unix.ClockGettime(unix.CLOCK_MONOTONIC, &ts)
	fmt.Fprintf(os.Stderr, "rendezvous %d %s\n", ts.Sec*1000+ts.Nsec/1_000_000, stage)
}

// workerPlatformConfig 只描述 sentry 与执行进程的接线。地址都是客体
// 逻辑地址；执行进程各自选择的宿主基址从不传给 sentry。
type workerPlatformConfig struct {
	host           *workerhost.Host
	nativeThreads  int
	maxUserAddress hostarch.Addr
}

// NewWorker 沿用 systrap 的 Context、队列和现场协议，执行端由宿主
// 进程管理。调用前须由 Host.PrepareInitial 确认第一个 worker 的容量。
func NewWorker(opts platform.Options, host *workerhost.Host, nativeThreads int,
	maxUserAddress hostarch.Addr) (*Systrap, error) {
	if host == nil || nativeThreads <= 0 || nativeThreads > 128 ||
		maxUserAddress <= platform.SystemMMapMinAddr() ||
		uint64(maxUserAddress)%hostarch.PageSize != 0 {
		return nil, fmt.Errorf("rosetta: worker 平台参数非法")
	}
	configureSystrapAddressSpace()
	archState.Init()
	maxSysmsgThreads = nativeThreads
	maxChildThreads = nativeThreads + 1
	disableSyscallPatching = true
	neverEnableFastPath = true
	initSleepTimeouts()
	barrier := <-hostmm.Probe(false)
	return &Systrap{
		UseHostGlobalMemoryBarrier: platform.UseHostGlobalMemoryBarrier{MemBarrier: barrier},
		worker: &workerPlatformConfig{
			host: host, nativeThreads: nativeThreads, maxUserAddress: maxUserAddress,
		},
	}, nil
}

func (p *Systrap) newWorkerAddressSpace() (platform.AddressSpace, error) {
	shared, err := newWorkerShared()
	if err != nil {
		return nil, err
	}
	rzvLog("attach.begin")
	attachment, err := p.worker.host.Attach(context.Background(), shared.queueFD,
		shared.contextsFD, shared.syscallFD, shared.courierFD, p.worker.nativeThreads)
	rzvLog("attach.done")
	if err != nil {
		shared.close()
		return nil, err
	}
	if attachment.GuestLo != 0 || attachment.GuestHi != uint64(p.worker.maxUserAddress) {
		_ = attachment.Close()
		shared.close()
		return nil, fmt.Errorf("rosetta: worker 逻辑容量与平台承诺不符")
	}
	space, err := newWorkerAddressSpace(shared, 0, attachment.GuestHi,
		attachment, p.worker.nativeThreads)
	if err != nil {
		_ = attachment.Close()
		shared.close()
		return nil, err
	}
	rzvLog("space.ready")
	return space, nil
}

func workerSubprocess(as platform.AddressSpace) *subprocess {
	return as.(*workerAddressSpace).subproc
}
