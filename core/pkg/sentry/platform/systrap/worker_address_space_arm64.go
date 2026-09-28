//go:build (android || linux) && arm64

package systrap

import (
	"context"
	"fmt"
	"io"
	"sync"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/usertrap"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/pool"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

// workerAddressSpace 保留 systrap AddressSpace 的文件映射语义，映射
// 操作由原版 syscallThread 共享消息页驱动宿主 worker。
// 每个实例独占一组共享页和一个 worker 进程。
type workerAddressSpace struct {
	platform.NoAddressSpaceIO
	shared *workerShared
	worker interface {
		io.Closer
		Check(context.Context) error
	}
	release   sync.Once
	closeOnce sync.Once
	subproc   *subprocess
}

func newWorkerAddressSpace(shared *workerShared, lo, hi uint64,
	worker interface {
		io.Closer
		Check(context.Context) error
	}, nativeThreads int) (*workerAddressSpace, error) {
	if shared == nil || worker == nil {
		return nil, fmt.Errorf("systrap: 地址空间缺少共享页或 worker")
	}
	if err := shared.bindWindow(lo, hi); err != nil {
		return nil, err
	}
	a := &workerAddressSpace{shared: shared, worker: worker}
	s := &subprocess{
		worker:              a,
		contextQueue:        shared.queue,
		threadContextRegion: shared.contexts,
		threadContextPool:   pool.Pool{Start: 0, Limit: maxGuestContexts},
		syscallThread:       shared.syscall,
		usertrap:            usertrap.New(),
		sysmsgThreads:       make(map[uint32]*sysmsgThread),
		faultedContexts:     make(map[*platformContext]struct{}),
		numSysmsgThreads:    nativeThreads,
	}
	s.subprocessRefs.InitRefs()
	shared.syscall.subproc = s
	a.subproc = s
	return a, nil
}

// MapFile implements platform.AddressSpace.MapFile.
func (a *workerAddressSpace) MapFile(addr hostarch.Addr, f memmap.File, fr memmap.FileRange, at hostarch.AccessType, precommit bool) error {
	if f == nil || fr.Length() == 0 || !at.Any() {
		return fmt.Errorf("systrap: MapFile 参数非法")
	}
	fd, err := f.DataFD(fr)
	if err != nil {
		return err
	}
	return a.shared.mapFileFD(uint64(addr), fr.Length(), fd, fr.Start, int(at.Prot()), precommit)
}

// Unmap implements platform.AddressSpace.Unmap.
func (a *workerAddressSpace) Unmap(addr hostarch.Addr, length uint64) {
	if err := a.shared.unmap(uint64(addr), length); err != nil {
		panic(fmt.Sprintf("systrap: worker Unmap(%#x, %#x): %v", addr, length, err))
	}
}

// Release 结束宿主 worker 后，释放 sentry 一侧的 memfd 映射。
// worker 自身的映射由其进程生命周期管理。
func (a *workerAddressSpace) Release() {
	a.release.Do(func() {
		a.subproc.DecRef(a.subproc.release)
	})
}

func (a *workerAddressSpace) closeResources() {
	a.closeOnce.Do(func() {
		if err := a.worker.Close(); err != nil {
			log.Warningf("systrap: 释放 worker 地址空间: %v", err)
		}
		a.shared.close()
	})
}

func (*workerAddressSpace) PreFork()  {}
func (*workerAddressSpace) PostFork() {}

var _ platform.AddressSpace = (*workerAddressSpace)(nil)
