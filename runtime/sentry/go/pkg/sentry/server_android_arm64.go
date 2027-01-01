//go:build android && arm64

// Package sentry 在 Sentry PID 内装配容器唯一的 gVisor 内核。
// Sentry 实例由 Kotlin 的 SentryControl 经 gobind 驱动;地址空间所需的
// executor 经本 Employee 的 EmployeeHost 向 Supervisor 申请。
package sentry

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"sync"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/assets"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/usb"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/platform/asl"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

const (
	// checkpointImage is the statefile inside a checkpoint directory, as in runsc.
	checkpointImage  = "checkpoint.img"
	checkpointBuffer = 1 << 20
	metadataCapacity = "asl.logical-capacity"
)

// Sentry holds the gVisor kernel and lifecycle state for one container.
//
//gobind:object
type Sentry struct {
	containerID    string
	spec           specs.Spec
	sources        boot.Sources
	hostFontImages []boot.HostFontImage
	host           *hostedhost.Host
	platform       *asl.Platform

	mu                sync.Mutex
	shutdownMu        sync.Mutex
	caCertsApplyMu    sync.Mutex // serializes runtime.UpdateCACerts; lock order: caCertsApplyMu -> mu
	runtime           *boot.Runtime
	resources         assets.Resources
	dataDir           string
	status            hostedpb.ContainerStatus
	exitCode          int32
	done              context.Context
	finish            context.CancelFunc
	stopping          bool
	starting          bool
	trace             *traceCapture                 // protected by mu
	network           []networkChange               // protected by mu; kept until the kernel exists
	networkBinding    gateway.NetworkBinding        // protected by mu; applied before runtime.Start
	subcontainers     map[string]*subcontainerEntry // protected by mu
	caCertsPEM        []byte                        // protected by mu
	caCertsGen        uint64                        // protected by mu
	caCertsAppliedGen uint64                        // protected by caCertsApplyMu

	// usbMu is disjoint from mu and caCertsApplyMu; lock order: usbMu -> Hub.applyMu -> Hub.mu.
	usbMu        sync.Mutex
	usbSnapshots map[uint32]proxy.USBDeviceSnapshot
	usbBuilding  bool
	usbPending   []usbPendingEvent
	usbHub       *usb.Hub
	usbClosed    bool
	power        powerSupplyState
}

func closeFDs(fds []int) {
	closed := make(map[int]struct{}, len(fds))
	for _, fd := range fds {
		if fd >= 0 {
			if _, duplicate := closed[fd]; duplicate {
				continue
			}
			closed[fd] = struct{}{}
			_ = unix.Close(fd)
		}
	}
}

// detachStdio replaces missing stdio with pipes owned by this process: stdin
// reads EOF and output is discarded until the guest closes it. Callers that
// forward stdio also pass pipes, so a checkpoint restores into either mode.
func detachStdio(stdio *[3]int) error {
	for guest, fd := range stdio {
		if fd >= 0 {
			continue
		}
		var ends [2]int
		if err := unix.Pipe2(ends[:], unix.O_CLOEXEC); err != nil {
			return fmt.Errorf("sentry: stdio %d 管道: %w", guest, err)
		}
		if guest == 0 {
			_ = unix.Close(ends[1])
			stdio[guest] = ends[0]
			continue
		}
		stdio[guest] = ends[1]
		// A non-blocking FD makes os.File wait in the runtime poller instead of
		// holding a thread.
		if err := unix.SetNonblock(ends[0], true); err != nil {
			_ = unix.Close(ends[0])
			return fmt.Errorf("sentry: stdio %d 管道: %w", guest, err)
		}
		output := os.NewFile(uintptr(ends[0]), "detached-stdio")
		go func() {
			_, _ = io.Copy(io.Discard, output)
			_ = output.Close()
		}()
	}
	return nil
}

// SwapHost reconnects the running Sentry to the Supervisor after adoption.
func (s *Sentry) SwapHost(session proxy.SentryHostProxy) error {
	if session == nil {
		return fmt.Errorf("sentry: 认养会话为空")
	}
	s.host.SwapHost(session)
	return nil
}

// Start 启动容器 init:decorfs 挂载 + 内核引导 + stdio 落位。
func (s *Sentry) Start(ctx context.Context, stdinFD, stdoutFD, stderrFD int64) error {
	stdio := [3]int{int(stdinFD), int(stdoutFD), int(stderrFD)}
	if err := ctx.Err(); err != nil {
		closeFDs(stdio[:])
		return err
	}
	return s.launch(stdio, func(in launchBuildInputs) (*boot.Runtime, error) {
		runtime, err := boot.NewWithOptions(in.hosted, &s.spec, 0, in.memory, s.resources, s.dataDir, s.sources, boot.RuntimeOptions{
			EnsureSingleton:    s.host.EnsureSingleton,
			HostFontImages:     s.hostFontImages,
			CACertsPEM:         in.initialPEM,
			USBHost:            sentryUSBHost{host: s.host},
			InitialUSBDevices:  in.initialUSB,
			InitialPowerSupply: in.initialPower,
		})
		if err != nil {
			return nil, err
		}
		if err := runtime.Stage(s.containerID, in.stdio); err != nil {
			runtime.Close()
			return nil, err
		}
		return runtime, nil
	})
}

// Restore 从 imageDir 的 checkpoint 重建内核并继续运行;stdio 成为恢复后
// init 的标准输入输出。OCI root/mounts 必须与 checkpoint 时相同。
func (s *Sentry) Restore(ctx context.Context, imageDir string, stdinFD, stdoutFD, stderrFD int64) error {
	stdio := [3]int{int(stdinFD), int(stdoutFD), int(stderrFD)}
	if err := ctx.Err(); err != nil {
		closeFDs(stdio[:])
		return err
	}
	if !filepath.IsAbs(imageDir) {
		closeFDs(stdio[:])
		return fmt.Errorf("sentry: checkpoint 路径必须是绝对路径: %q", imageDir)
	}
	image, err := boot.OpenImage(filepath.Join(imageDir, checkpointImage))
	if err != nil {
		closeFDs(stdio[:])
		return err
	}
	defer func() { _ = image.Close() }()
	// 恢复的 MM 布局沿用 checkpoint 时的逻辑地址上限,新执行端必须覆盖它。
	capacity, err := strconv.ParseUint(image.Metadata[metadataCapacity], 10, 64)
	if err == nil {
		err = s.host.CommitCapacity(capacity)
	}
	if err != nil {
		closeFDs(stdio[:])
		return fmt.Errorf("sentry: checkpoint 逻辑容量 %q: %w", image.Metadata[metadataCapacity], err)
	}
	return s.launch(stdio, func(in launchBuildInputs) (*boot.Runtime, error) {
		runtime, err := boot.RestoreWithOptions(in.hosted, &s.spec, in.memory, s.resources, s.dataDir, s.sources, image, in.stdio, boot.RuntimeOptions{
			HostFontImages:     s.hostFontImages,
			CACertsPEM:         in.initialPEM,
			InitialPowerSupply: in.initialPower,
		})
		if err != nil {
			// LoadFrom may leave a partial object graph that cannot be released.
			// shutdown wakes WaitDone so the Employee terminates its hosting process.
			s.shutdown(nil)
		}
		return runtime, err
	})
}

// launch 建立平台与 MemoryFile,由 build 装配 runtime,随后启动并跟踪 init。
// build 拥有 memory,失败时负责释放。缺失(-1)的 stdio 由 detachStdio 补齐。
func (s *Sentry) launch(stdio [3]int, build func(launchBuildInputs) (*boot.Runtime, error)) error {
	defer closeFDs(stdio[:])
	s.mu.Lock()
	if s.runtime != nil || s.stopping || s.starting {
		s.mu.Unlock()
		return fmt.Errorf("sentry: 容器已启动")
	}
	s.starting = true
	initialPEM, initialGen := s.caCertsPEM, s.caCertsGen
	s.mu.Unlock()
	defer func() {
		s.mu.Lock()
		s.starting = false
		s.mu.Unlock()
	}()
	if err := detachStdio(&stdio); err != nil {
		return err
	}
	// platform 在锁内发布:Supervisor 可经 Binder 并发调用 TrimIdleExecutors。
	s.mu.Lock()
	hosted := s.platform
	s.mu.Unlock()
	var err error
	if hosted == nil {
		hosted, err = asl.New(platform.Options{}, s.host, hostedhost.NativeThreadPoolSize())
		if err != nil {
			return err
		}
		s.mu.Lock()
		s.platform = hosted
		s.mu.Unlock()
	}
	memory, err := s.host.NewMemoryFile("asl-sentry-memory")
	if err != nil {
		return err
	}
	initialUSB := s.prepareUSBForBuild()
	initialPower := s.preparePowerSupplyForBuild()
	hubsPublished := false
	defer func() {
		if !hubsPublished {
			s.rollbackUSBBuild()
			s.rollbackPowerSupplyBuild()
		}
	}()
	runtime, err := build(launchBuildInputs{
		hosted:       hosted,
		memory:       memory,
		stdio:        stdio,
		initialPEM:   initialPEM,
		initialUSB:   initialUSB,
		initialPower: initialPower,
	})
	if err != nil {
		return err
	}
	if err := s.publishRuntimeWithCACerts(runtime, initialGen); err != nil {
		return err
	}
	s.publishUSBHub(runtime.USBHub())
	s.publishPowerSupplyHub(runtime.PowerSupplyHub())
	hubsPublished = true
	if _, err := runtime.Start(); err != nil {
		// Stage 已发布的 runtime 不能永远挂在 created。decorfs 连接
		// 和地址空间在当前 sentry 生命周期内清理,由宿主观察终态。
		s.mu.Lock()
		s.status, s.exitCode = hostedpb.ContainerStatus_CONTAINER_STOPPED, -1
		s.mu.Unlock()
		s.shutdown(nil)
		return err
	}
	s.mu.Lock()
	if !s.stopping && s.status != hostedpb.ContainerStatus_CONTAINER_STOPPED {
		s.status = hostedpb.ContainerStatus_CONTAINER_RUNNING
	}
	s.mu.Unlock()
	go func() {
		code, err := runtime.Wait()
		if err != nil {
			/* Wait 失败(如 runtime 被 Stop 关闭)也必须收尾:
			 * 不上报会让容器台账永挂 running。 */
			code = -1
		}
		s.mu.Lock()
		s.status, s.exitCode = hostedpb.ContainerStatus_CONTAINER_STOPPED, code
		shouldClose := len(s.subcontainers) == 0
		if shouldClose {
			s.stopping = true
		}
		s.mu.Unlock()
		s.host.ContainerExited(int64(code))
		if !shouldClose {
			return
		}
		// 正常 init 退出也要等执行端停止和死亡哨兵回收,不能先杀
		// sentry 进程让 executor 把正常结束误判为控制连接突然死亡。
		s.shutdown(runtime)
	}()
	return nil
}

// Checkpoint 把运行中的容器内核保存为 imageDir 下的 checkpoint 镜像。
// leaveRunning 为 false 时,镜像落盘后容器内全部进程以 0 退出,与
// runsc checkpoint 的缺省语义相同;写入失败时容器继续运行。
func (s *Sentry) Checkpoint(ctx context.Context, imageDir string, leaveRunning bool) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	runtime, err := s.current()
	if err != nil {
		return err
	}
	if !filepath.IsAbs(imageDir) {
		return fmt.Errorf("sentry: checkpoint 路径必须是绝对路径: %q", imageDir)
	}
	if err := os.MkdirAll(imageDir, 0o700); err != nil {
		return err
	}
	file, err := os.CreateTemp(imageDir, "."+checkpointImage+"-*")
	if err != nil {
		return err
	}
	committed := false
	defer func() {
		if !committed {
			_ = file.Close()
			_ = os.Remove(file.Name())
		}
	}()
	buffered := bufio.NewWriterSize(file, checkpointBuffer)
	commit := func() error {
		if err := buffered.Flush(); err != nil {
			return err
		}
		if err := file.Sync(); err != nil {
			return err
		}
		if err := file.Close(); err != nil {
			return err
		}
		if err := os.Rename(file.Name(), filepath.Join(imageDir, checkpointImage)); err != nil {
			return err
		}
		committed = true
		dir, err := os.Open(imageDir)
		if err != nil {
			return err
		}
		defer func() { _ = dir.Close() }()
		return dir.Sync()
	}
	metadata := map[string]string{metadataCapacity: strconv.FormatUint(s.host.LogicalCapacity(), 10)}
	return runtime.Checkpoint(buffered, commit, metadata, leaveRunning)
}

func (s *Sentry) current() (*boot.Runtime, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.runtime == nil {
		return nil, fmt.Errorf("sentry: 容器尚未启动")
	}
	return s.runtime, nil
}

// runtimeContainerID 把外部传入的根容器 ID（恢复后可与内核内保存的 ID 不同）
// 映射为 boot.Runtime 的根容器 ID；子容器 ID 原样透传。
func (s *Sentry) runtimeContainerID(runtime *boot.Runtime, containerID string) string {
	if containerID == "" || containerID == s.containerID {
		return runtime.ID
	}
	return containerID
}

func (s *Sentry) callContext(ctx context.Context) (context.Context, context.CancelFunc) {
	merged, cancel := context.WithCancel(ctx)
	stop := context.AfterFunc(s.done, cancel)
	return merged, func() {
		stop()
		cancel()
	}
}

func (s *Sentry) wrapCallErr(ctx context.Context, err error) error {
	if err == nil {
		return nil
	}
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if s.done.Err() != nil {
		return errors.New("sentry: 容器已停止")
	}
	return err
}

func (s *Sentry) Pause(ctx context.Context) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	runtime, err := s.current()
	if err != nil {
		return err
	}
	if err := runtime.Pause(); err != nil {
		return err
	}
	s.mu.Lock()
	if !s.stopping && s.status != hostedpb.ContainerStatus_CONTAINER_STOPPED {
		s.status = hostedpb.ContainerStatus_CONTAINER_PAUSED
	}
	s.mu.Unlock()
	return nil
}

func (s *Sentry) Resume(ctx context.Context) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	runtime, err := s.current()
	if err != nil {
		return err
	}
	if err := runtime.Resume(); err != nil {
		return err
	}
	s.mu.Lock()
	if !s.stopping && s.status != hostedpb.ContainerStatus_CONTAINER_STOPPED {
		s.status = hostedpb.ContainerStatus_CONTAINER_RUNNING
	}
	s.mu.Unlock()
	return nil
}

func (s *Sentry) Signal(containerID string, signo int64, all bool) error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.SignalFor(s.runtimeContainerID(runtime, containerID), int32(signo), all)
}

func (s *Sentry) SignalForeground(containerID string, signo int64) error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.SignalForegroundFor(s.runtimeContainerID(runtime, containerID), int32(signo))
}

// StateSnapshot 是一次状态查询的只读结果,不引用可变运行状态。
//
//gobind:record
type StateSnapshot struct {
	// Status 是 hostedpb.ContainerStatus 的数值。
	Status   int64
	ExitCode int64
}

// State 回报内核侧的容器状态与退出码。
func (s *Sentry) State() StateSnapshot {
	s.mu.Lock()
	status, code := s.status, s.exitCode
	s.mu.Unlock()
	return StateSnapshot{Status: int64(status), ExitCode: int64(code)}
}

func (s *Sentry) ReadCgroupControl(ctx context.Context, controller, groupPath, name string) (string, error) {
	if err := ctx.Err(); err != nil {
		return "", err
	}
	runtime, err := s.current()
	if err != nil {
		return "", err
	}
	return runtime.ReadCgroupControl(controller, groupPath, name)
}

func (s *Sentry) WriteCgroupControl(ctx context.Context, controller, groupPath, name, value string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.WriteCgroupControl(controller, groupPath, name, value)
}

func (s *Sentry) UpdatePidsLimit(ctx context.Context, limit int64) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.UpdatePidsLimit(limit)
}

// Stop 关停内核 runtime;地址空间随进程消亡(self-termination 兜底)。
func (s *Sentry) Stop(_ context.Context) error {
	s.shutdown(nil)
	return nil
}

// shutdown idempotently tears down the platform, runtime, trace capture, and
// pending network changes, pairing BeginShutdown and FinishShutdown.
func (s *Sentry) shutdown(runtime *boot.Runtime) {
	s.shutdownMu.Lock()
	defer s.shutdownMu.Unlock()

	s.mu.Lock()
	s.stopping = true
	if runtime == nil {
		runtime = s.runtime
	}
	hosted := s.platform
	if s.runtime == nil {
		s.status = hostedpb.ContainerStatus_CONTAINER_STOPPED
		s.exitCode = -1
	}
	pending := s.network
	s.network = nil
	s.mu.Unlock()
	s.closeUSBState()
	s.closePowerSupplyState()
	releaseNetwork(pending)
	if hosted != nil {
		hosted.BeginShutdown()
	}
	if runtime != nil {
		runtime.Close()
	}
	if hosted != nil {
		hosted.FinishShutdown()
	}
	s.closeTrace()
	s.finish()
}

// WaitDone resolves when the container stops or Stop completes.
func (s *Sentry) WaitDone(ctx context.Context) error {
	select {
	case <-s.done.Done():
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

// TrimIdleExecutors retires only hosted available subprocesses.
func (s *Sentry) TrimIdleExecutors(ctx context.Context) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	s.mu.Lock()
	p := s.platform
	s.mu.Unlock()
	if p != nil {
		p.TrimIdle()
	}
	return nil
}

// ExecutorUsage is queried only for management snapshots, not on borrow/return.
func (s *Sentry) ExecutorUsage() ([]byte, error) {
	s.mu.Lock()
	p := s.platform
	s.mu.Unlock()
	var values map[string]hostedpb.ExecutorPhase
	if p != nil {
		values = p.ExecutorUsage()
	}
	snapshot := &hostedpb.ExecutorUsageSnapshot{
		Executors: make([]*hostedpb.ExecutorUsageEntry, 0, len(values)),
	}
	for employeeID, phase := range values {
		if phase == hostedpb.ExecutorPhase_UNSPECIFIED {
			return nil, fmt.Errorf("sentry: executor %q 的状态无效", employeeID)
		}
		snapshot.Executors = append(snapshot.Executors, &hostedpb.ExecutorUsageEntry{
			EmployeeId: employeeID, Phase: phase,
		})
	}
	return proto.Marshal(snapshot)
}
