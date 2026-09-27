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
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/memmap"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap/sysmsg"
	"github.com/LukeXeon/rosetta/core/pkg/workers/executor"
)

type probeMappedFile struct {
	memmap.File
	fd int
}

func (f probeMappedFile) DataFD(memmap.FileRange) (int, error) { return f.fd, nil }

func probeOriginalSwitch(as *androidAddressSpace, codeAddr, dataAddr, stackTop uint64) error {
	archState.Init()
	ac := arch.New(arch.ARM64)
	regs := &ac.StateData().Regs
	for index := range regs.Regs {
		regs.Regs[index] = 0x100 + uint64(index)
	}
	regs.Regs[11] = dataAddr
	regs.Pc = codeAddr
	regs.Sp = stackTop
	regs.Pstate = 0x40000000
	if !ac.SetTLS(0xbeef) {
		return fmt.Errorf("systrap 原版 Switch: 初始 TLS 非法")
	}
	c := &platformContext{needRestoreFPState: true}
	if err := as.subproc.activateContext(c); err != nil {
		return err
	}
	defer c.Release()
	for round := 0; round < 3; round++ {
		isSyscall, patched, _, err := as.subproc.switchToApp(c, ac)
		if err != nil {
			return fmt.Errorf("systrap 原版 Switch 第 %d 次: %w", round+1, err)
		}
		if !isSyscall || patched || regs.Regs[10] != 0x1122334455667788 {
			return fmt.Errorf("systrap 原版 Switch 第 %d 次没有取得预期现场", round+1)
		}
		switch round {
		case 0:
			if regs.Pc != codeAddr+12 || regs.Regs[19] != 0x113 || ac.TLS() != 0xbeef {
				return fmt.Errorf("systrap 原版 Switch 首次现场错误")
			}
			regs.Regs[0] = 101
		case 1:
			if regs.Pc != codeAddr+20 || regs.Regs[0] != 101 {
				return fmt.Errorf("systrap 原版 Switch 同上下文直返失败")
			}
			regs.Pc = codeAddr + 32
			regs.Regs[0] = 202
			regs.Regs[19] = 0x313
			if !ac.SetTLS(0xcafe) {
				return fmt.Errorf("systrap 原版 Switch 切换 TLS 非法")
			}
		case 2:
			if regs.Pc != codeAddr+44 || regs.Regs[0] != 202 ||
				regs.Regs[9] != 0xcafe || regs.Regs[19] != 0x313 || ac.TLS() != 0xcafe {
				return fmt.Errorf("systrap 原版 Switch 切换现场失败")
			}
		}
	}
	return nil
}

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
	addressSpace, err := newAndroidAddressSpace(shared, lo, hi, client)
	if err != nil {
		return err
	}
	defer addressSpace.Release()
	codeFD, err := unix.MemfdCreate("rosetta-fgs-code", unix.MFD_CLOEXEC)
	if err != nil {
		return err
	}
	defer unix.Close(codeFD)
	if err := unix.Ftruncate(codeFD, 4096); err != nil {
		return err
	}
	dataFD, err := unix.MemfdCreate("rosetta-fgs-data", unix.MFD_CLOEXEC)
	if err != nil {
		return err
	}
	defer unix.Close(dataFD)
	if err := unix.Ftruncate(dataFD, 4096); err != nil {
		return err
	}
	const dataValue uint64 = 0x1122334455667788
	var data [8]byte
	binary.LittleEndian.PutUint64(data[:], dataValue)
	if _, err := unix.Pwrite(dataFD, data[:], 0); err != nil {
		return err
	}
	var code [48]byte
	binary.LittleEndian.PutUint32(code[0:4], 0xf940016a)   // ldr x10, [x11]
	binary.LittleEndian.PutUint32(code[4:8], 0xd2801588)   // mov x8, #172
	binary.LittleEndian.PutUint32(code[8:12], 0xd4000001)  // svc #0
	binary.LittleEndian.PutUint32(code[12:16], 0xd2801588) // mov x8, #172
	binary.LittleEndian.PutUint32(code[16:20], 0xd4000001) // svc #0
	binary.LittleEndian.PutUint32(code[20:24], 0x14000000) // b .
	binary.LittleEndian.PutUint32(code[32:36], 0xd53bd049) // mrs x9, tpidr_el0
	binary.LittleEndian.PutUint32(code[36:40], 0xd2801588) // mov x8, #172
	binary.LittleEndian.PutUint32(code[40:44], 0xd4000001) // svc #0
	binary.LittleEndian.PutUint32(code[44:48], 0x14000000) // b .
	if _, err := unix.Pwrite(codeFD, code[:], 0); err != nil {
		return err
	}
	fr := memmap.FileRange{Start: 0, End: 4096}
	if err := addressSpace.MapFile(hostarch.Addr(lo), probeMappedFile{fd: codeFD},
		fr, hostarch.ReadExecute, false); err != nil {
		return fmt.Errorf("worker 映射客体代码: %w", err)
	}
	dataAddr := lo + 4*4096
	if err := addressSpace.MapFile(hostarch.Addr(dataAddr), probeMappedFile{fd: dataFD},
		fr, hostarch.Read, false); err != nil {
		return fmt.Errorf("worker 映射客体数据: %w", err)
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
	for index := range slot.Regs.Regs {
		slot.Regs.Regs[index] = 0x100 + uint64(index)
	}
	slot.Regs.Regs[11] = dataAddr
	slot.Regs.Pc = lo
	slot.Regs.Sp = stackBase + stackBytes
	slot.Regs.Pstate = 0x40000000
	binary.LittleEndian.PutUint32(slot.FPState[:4], 1<<27)
	binary.LittleEndian.PutUint32(slot.FPState[4:8], 1<<22)
	slot.FPState[8] = 0x44
	slot.FPState[8+31*16] = 0x55
	slot.TLS = 0xbeef
	sc := &sharedContext{contextID: contextID, shared: slot}
	resume := func() error {
		slot.State.Set(sysmsg.ContextStateNone)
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
		if slot.State.Get() != sysmsg.ContextStateSyscallTrap {
			return fmt.Errorf("FGS 客体交回状态错误: %d", slot.State.Get())
		}
		return nil
	}
	if err := resume(); err != nil {
		return err
	}
	if slot.Regs.Pc != lo+12 || slot.Regs.Regs[8] != 172 ||
		slot.Regs.Regs[10] != dataValue ||
		slot.Regs.Regs[16] != 0x110 || slot.Regs.Regs[17] != 0x111 ||
		slot.Regs.Regs[18] != 0x112 || slot.Regs.Regs[19] != 0x113 ||
		slot.Regs.Sp != stackBase+stackBytes || slot.Regs.Pstate&0xf0000000 != 0x40000000 ||
		binary.LittleEndian.Uint32(slot.FPState[:4]) != 1<<27 ||
		binary.LittleEndian.Uint32(slot.FPState[4:8]) != 1<<22 ||
		slot.FPState[8] != 0x44 || slot.FPState[8+31*16] != 0x55 || slot.TLS != 0xbeef {
		return fmt.Errorf("FGS 首次现场错误: pc=%#x sp=%#x x16=%#x x17=%#x x18=%#x x19=%#x tls=%#x",
			slot.Regs.Pc, slot.Regs.Sp, slot.Regs.Regs[16], slot.Regs.Regs[17],
			slot.Regs.Regs[18], slot.Regs.Regs[19], slot.TLS)
	}
	slot.Regs.Regs[0] = 101
	if err := resume(); err != nil {
		return err
	}
	if slot.Regs.Pc != lo+20 || slot.Regs.Regs[0] != 101 || slot.Regs.Regs[10] != dataValue {
		return fmt.Errorf("FGS 同上下文直返失败: pc=%#x x0=%d", slot.Regs.Pc, slot.Regs.Regs[0])
	}
	slot.Regs.Pc = lo + 32
	slot.Regs.Regs[0] = 202
	slot.Regs.Regs[19] = 0x313
	slot.TLS = 0xcafe
	if err := resume(); err != nil {
		return err
	}
	if slot.Regs.Pc != lo+44 || slot.Regs.Regs[0] != 202 ||
		slot.Regs.Regs[9] != 0xcafe || slot.Regs.Regs[18] != 0x112 ||
		slot.Regs.Regs[19] != 0x313 ||
		slot.Regs.Regs[10] != dataValue ||
		slot.FPState[8] != 0x44 || slot.FPState[8+31*16] != 0x55 {
		return fmt.Errorf("FGS 上下文切换失败: pc=%#x x0=%d x9=%#x x19=%#x",
			slot.Regs.Pc, slot.Regs.Regs[0], slot.Regs.Regs[9], slot.Regs.Regs[19])
	}
	if err := probeOriginalSwitch(addressSpace, lo, dataAddr, stackBase+stackBytes); err != nil {
		return err
	}
	addressSpace.Unmap(hostarch.Addr(dataAddr), 4096)
	if err := client.Detach(ctx, containerID, nonce); err != nil {
		return fmt.Errorf("worker 释放地址空间: %w", err)
	}
	return nil
}
