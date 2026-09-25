//go:build android && arm64

package systrap

import (
	"fmt"
	"io"
	"sync"

	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/memmap"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

// androidAddressSpace 保留 systrap AddressSpace 的文件映射语义，映射
// 操作由原版 syscallThread 共享消息页驱动当前 Android Service worker。
// 每个实例独占一组共享页和一个 worker Service 进程。
type androidAddressSpace struct {
	platform.NoAddressSpaceIO
	shared  *androidShared
	worker  io.Closer
	release sync.Once
}

func newAndroidAddressSpace(shared *androidShared, lo, hi uint64, worker io.Closer) (*androidAddressSpace, error) {
	if shared == nil || worker == nil {
		return nil, fmt.Errorf("systrap: Android 地址空间缺少共享页或 worker")
	}
	if err := shared.bindWindow(lo, hi); err != nil {
		return nil, err
	}
	return &androidAddressSpace{shared: shared, worker: worker}, nil
}

// MapFile implements platform.AddressSpace.MapFile.
func (a *androidAddressSpace) MapFile(addr hostarch.Addr, f memmap.File, fr memmap.FileRange, at hostarch.AccessType, precommit bool) error {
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
func (a *androidAddressSpace) Unmap(addr hostarch.Addr, length uint64) {
	if err := a.shared.unmap(uint64(addr), length); err != nil {
		panic(fmt.Sprintf("systrap: Android Unmap(%#x, %#x): %v", addr, length, err))
	}
}

// Release first ends the Service role, then drops the sentry's memfd mappings.
// The worker's own mappings remain valid until Kotlin terminates its PID.
func (a *androidAddressSpace) Release() {
	a.release.Do(func() {
		if err := a.worker.Close(); err != nil {
			log.Warningf("systrap: 释放 Android worker 地址空间: %v", err)
		}
		a.shared.close()
	})
}

func (*androidAddressSpace) PreFork()  {}
func (*androidAddressSpace) PostFork() {}

var _ platform.AddressSpace = (*androidAddressSpace)(nil)
