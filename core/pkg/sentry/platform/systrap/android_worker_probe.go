//go:build android && arm64 && cgo && rosetta_probe

package systrap

import (
	"context"
	"encoding/binary"
	"fmt"
	"os"
	"sync/atomic"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/arch"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"github.com/LukeXeon/rosetta/core/pkg/workers/executor"
)

// ProbeAndroidWorker 在 FGS Service PID 内沿原版共享协议执行一次 arm64 svc。
// 该入口只随 rosetta_probe 构建标签编入设备探针，产品包不包含。
func ProbeAndroidWorker(ctx context.Context) error {
	memberID := fmt.Sprintf("fgs-exec-%d", os.Getpid())
	runtime, err := executor.NewRuntime(memberID, "fgs-probe", "fgs-probe-nonce")
	if err != nil {
		return err
	}
	go runtime.Start(ctx)
	defer runtime.Stop(context.Background())
	return ProbeAndroidWorkerRemote(ctx, memberID, "fgs-probe", "fgs-probe-nonce")
}

// ProbeAndroidWorkerRemote 用于验证两个独立 FGS Service PID 的共享协议。
func ProbeAndroidWorkerRemote(ctx context.Context, memberID, containerID, nonce string) error {
	shared, err := newAndroidShared()
	if err != nil {
		return err
	}
	defer shared.close()
	client, err := executor.NewClient(ctx, memberID)
	if err != nil {
		return err
	}
	defer client.Close()
	lo, hi, err := client.Attach(ctx, containerID, nonce, 1,
		shared.queueFD, shared.contextsFD, shared.syscallFD, shared.courierFD)
	if err != nil {
		return err
	}
	if hi-lo < 32*4096 {
		return fmt.Errorf("worker 客体地址窗过小")
	}
	// syscallThread 的请求与回复字段仍由上游实现读写；这里仅装配
	// 一个无需 ptrace 的本地宿主句柄。
	shared.syscall.subproc = &subprocess{}
	codeFD, err := unix.MemfdCreate("rosetta-fgs-code", unix.MFD_CLOEXEC)
	if err != nil {
		return err
	}
	defer unix.Close(codeFD)
	if err := unix.Ftruncate(codeFD, 4096); err != nil {
		return err
	}
	var code [12]byte
	binary.LittleEndian.PutUint32(code[0:4], 0xd2801588)  // mov x8, #172
	binary.LittleEndian.PutUint32(code[4:8], 0xd4000001)  // svc #0
	binary.LittleEndian.PutUint32(code[8:12], 0x14000000) // b .
	if _, err := unix.Pwrite(codeFD, code[:], 0); err != nil {
		return err
	}
	if err := shared.courier.Send(codeFD); err != nil {
		return err
	}
	_, err = shared.syscall.syscall(unix.SYS_MMAP,
		arch.SyscallArgument{Value: uintptr(lo)},
		arch.SyscallArgument{Value: 4096},
		arch.SyscallArgument{Value: unix.PROT_READ | unix.PROT_EXEC},
		arch.SyscallArgument{Value: unix.MAP_SHARED | unix.MAP_FIXED},
		arch.SyscallArgument{Value: uintptr(codeFD)},
		arch.SyscallArgument{Value: 0})
	if err != nil {
		return fmt.Errorf("worker 映射客体代码: %w", err)
	}
	stackBase := lo + 8*4096
	const stackBytes = 16 * 4096
	_, err = shared.syscall.syscall(unix.SYS_MMAP,
		arch.SyscallArgument{Value: uintptr(stackBase)},
		arch.SyscallArgument{Value: stackBytes},
		arch.SyscallArgument{Value: unix.PROT_READ | unix.PROT_WRITE},
		arch.SyscallArgument{Value: unix.MAP_PRIVATE | unix.MAP_ANONYMOUS | unix.MAP_FIXED},
		arch.SyscallArgument{Value: 0},
		arch.SyscallArgument{Value: 0})
	if err != nil {
		return fmt.Errorf("worker 映射客体栈: %w", err)
	}
	const contextID = 7
	slot := shared.threadContext(contextID)
	slot.Init(invalidThreadID)
	slot.Regs.Pc = lo
	slot.Regs.Sp = stackBase + stackBytes
	slot.TLS = 0xbeef
	sc := &sharedContext{contextID: contextID, shared: slot}
	if err := shared.queue.add(sc); err != nil {
		return err
	}
	atomic.AddUint32(&shared.queue.numThreadsToWakeup, 1)
	shared.queue.wakeupSysmsgThread()
	deadline := time.Now().Add(8 * time.Second)
	for slot.State.Get() == sysmsg.ContextStateNone {
		if time.Now().After(deadline) {
			return fmt.Errorf("FGS 客体 svc 没有交回 systrap")
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(time.Millisecond):
		}
	}
	if slot.State.Get() != sysmsg.ContextStateSyscallTrap || slot.Regs.Pc != lo+8 ||
		slot.Regs.Regs[8] != 172 || slot.TLS != 0xbeef {
		return fmt.Errorf("FGS 客体现场错误: state=%d pc=%#x x8=%d tls=%#x",
			slot.State.Get(), slot.Regs.Pc, slot.Regs.Regs[8], slot.TLS)
	}
	return nil
}
