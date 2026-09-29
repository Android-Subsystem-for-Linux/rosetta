//go:build (android || linux) && arm64

package systrap

import (
	"context"
	"fmt"

	workerhost "github.com/LukeXeon/rosetta/core/pkg/workers/host"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/hostmm"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

// workerPlatformConfig 只描述 sentry 与执行进程的接线。地址都是客体
// 逻辑地址；执行进程各自选择的宿主基址从不传给 sentry。
// maxUserAddress 为 0 表示未学:首个 attach 的实际容量成为平台承诺
// (延迟学习,与 host 的逻辑上限同值)。
type workerPlatformConfig struct {
	host           *workerhost.Host
	nativeThreads  int
	maxUserAddress hostarch.Addr
}

// NewWorker 沿用 systrap 的 Context、队列和现场协议，执行端由宿主
// 进程管理。maxUserAddress 传 0 表示延迟学习(首个 attach 学容量)。
func NewWorker(opts platform.Options, host *workerhost.Host, nativeThreads int,
	maxUserAddress hostarch.Addr) (*Systrap, error) {
	if host == nil || nativeThreads <= 0 || nativeThreads > 128 ||
		maxUserAddress%hostarch.PageSize != 0 {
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
	attachment, err := p.worker.host.Attach(context.Background(), shared.queueFD,
		shared.contextsFD, shared.syscallFD, shared.courierFD, p.worker.nativeThreads)
	if err != nil {
		shared.close()
		return nil, err
	}
	if p.worker.maxUserAddress == 0 {
		// 延迟学习:首个容量即平台承诺(host 已按同值锚定)。
		p.worker.maxUserAddress = hostarch.Addr(attachment.GuestHi)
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
	return space, nil
}

func workerSubprocess(as platform.AddressSpace) *subprocess {
	return as.(*workerAddressSpace).subproc
}
