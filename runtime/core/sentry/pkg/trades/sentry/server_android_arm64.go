//go:build android && arm64

// Package sentry 在 Sentry PID 内装配容器唯一的 gVisor 内核。
// 工种对象由 Kotlin 的 SentryControl 经 gomobile 驱动;地址空间所需的
// executor 经本 Employee 的 EmployeeHost 向 Boss 申请。
package sentry

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"sync"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/assets"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/proxy"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/logcat"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/proctitle"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/boot"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/platform/asl"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

const (
	// checkpointImage is the statefile inside a checkpoint directory, as in runsc.
	checkpointImage  = "checkpoint.img"
	checkpointBuffer = 1 << 20
	metadataCapacity = "asl.logical-capacity"
)

// SentryCompletion receives the initialized Sentry from Bind.SentryBootAsync.
type SentryCompletion interface {
	Resolve(value *Sentry)
	Reject(msg string, canceled bool)
}

type Sentry struct {
	containerID string
	spec        specs.Spec
	sources     boot.Sources
	host        *hostedhost.Host
	platform    *asl.Platform

	mu            sync.Mutex
	shutdownMu    sync.Mutex
	runtime       *boot.Runtime
	resources     assets.Resources
	dataDir       string
	status        hostedpb.ContainerStatus
	exitCode      int32
	done          context.Context
	finish        context.CancelFunc
	stopping      bool
	starting      bool
	trace         *traceCapture                 // protected by mu
	network       []networkChange               // protected by mu; kept until the kernel exists
	subcontainers map[string]*subcontainerEntry // protected by mu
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

// Boot 是 attach 握手的首启语义:按 fixed OCI spec 与可选的 rootfs 挂载
// (encoded Rootfs) 准备平台与文件源,容器进入 created;真正的内核引导
// (boot.New/Stage/Start)在 Start 交付 stdio 时发生。
func Boot(containerID, dataDir, specJSON string, rootfs []byte, process proxy.ProcessHost, apk proxy.AssetFiles) (*Sentry, error) {
	return bootWithHost(containerID, dataDir, specJSON, rootfs, process, apk, hostedhost.New(process, apk))
}

// BootWithTransport 供脱离 Android Zygote 运行的独立 CLI 探针注入自定义执行端传输实现。
func BootWithTransport(
	containerID, dataDir, specJSON string,
	rootfs []byte,
	process proxy.ProcessHost,
	apk proxy.AssetFiles,
	openTransport func(proxy.SpawnedExecutor) (hostedhost.ExecutorTransport, error),
) (*Sentry, error) {
	return bootWithHost(
		containerID, dataDir, specJSON, rootfs, process, apk,
		hostedhost.NewWithTransport(process, apk, openTransport),
	)
}

func bootWithHost(
	containerID, dataDir, specJSON string,
	rootfs []byte,
	process proxy.ProcessHost,
	apk proxy.AssetFiles,
	host *hostedhost.Host,
) (*Sentry, error) {
	if err := proctitle.Set("runsc-sandbox"); err != nil {
		androidLog.Write(logcat.Warn, fmt.Sprintf("the sentry keeps its component name: %v", err))
	}
	if containerID == "" || !filepath.IsAbs(dataDir) || specJSON == "" || process == nil {
		return nil, fmt.Errorf("sentry: 角色参数不完整")
	}
	var spec specs.Spec
	if err := json.Unmarshal([]byte(specJSON), &spec); err != nil {
		return nil, fmt.Errorf("sentry: OCI spec: %w", err)
	}
	var mounts hostedpb.Rootfs
	if err := proto.Unmarshal(rootfs, &mounts); err != nil {
		return nil, fmt.Errorf("sentry: rootfs: %w", err)
	}
	srcs, err := boot.SourcesForSpec(&spec, &mounts)
	if err != nil {
		return nil, err
	}
	if apk != nil {
		// Mounted APK resources must follow the current Boss after adoption.
		apk = host
	}
	// 向客体暴露宿主 HWCAP(白名单见 cpuid.AllowedHWCap1/2)。
	cpuid.Initialize()
	done, finish := context.WithCancel(context.Background())
	return &Sentry{
		containerID: containerID, dataDir: dataDir,
		spec: spec, sources: srcs, host: host, resources: assets.New(apk),
		status: hostedpb.ContainerStatus_CONTAINER_CREATED, done: done, finish: finish,
	}, nil
}

// SwapHost reconnects the running Sentry to the Boss after adoption.
func (s *Sentry) SwapHost(session proxy.SentryHostProxy) error {
	if session == nil {
		return fmt.Errorf("sentry: 认养会话为空")
	}
	s.host.SwapHost(session)
	return nil
}

// StartAsync 启动容器 init:decorfs 挂载 + 内核引导 + stdio 落位。
func (s *Sentry) StartAsync(stdinFD, stdoutFD, stderrFD int64, cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		return s.start(stdinFD, stdoutFD, stderrFD)
	})
}

func (s *Sentry) start(stdinFD, stdoutFD, stderrFD int64) error {
	return s.launch([3]int{int(stdinFD), int(stdoutFD), int(stderrFD)}, func(hosted *asl.Platform, memory *pgalloc.MemoryFile, stdio [3]int) (*boot.Runtime, error) {
		runtime, err := boot.NewWithOptions(hosted, &s.spec, 0, memory, s.resources, s.dataDir, s.sources, boot.RuntimeOptions{
			EnsureSingleton: s.host.EnsureSingleton,
		})
		if err != nil {
			return nil, err
		}
		if err := runtime.Stage(s.containerID, stdio); err != nil {
			runtime.Close()
			return nil, err
		}
		return runtime, nil
	})
}

// RestoreAsync 从 imageDir 的 checkpoint 重建内核并继续运行;stdio 成为恢复后
// init 的标准输入输出。OCI root/mounts 必须与 checkpoint 时相同。
func (s *Sentry) RestoreAsync(imageDir string, stdinFD, stdoutFD, stderrFD int64, cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		return s.restore(imageDir, stdinFD, stdoutFD, stderrFD)
	})
}

func (s *Sentry) restore(imageDir string, stdinFD, stdoutFD, stderrFD int64) error {
	stdio := [3]int{int(stdinFD), int(stdoutFD), int(stderrFD)}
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
	return s.launch(stdio, func(hosted *asl.Platform, memory *pgalloc.MemoryFile, stdio [3]int) (*boot.Runtime, error) {
		runtime, err := boot.Restore(hosted, &s.spec, memory, s.resources, s.dataDir, s.sources, image, stdio)
		if err != nil {
			// LoadFrom may leave a partial object graph that cannot be released.
			// shutdown wakes WaitDoneAsync so the Employee terminates its hosting process.
			s.shutdown(nil)
		}
		return runtime, err
	})
}

// launch 建立平台与 MemoryFile,由 build 装配 runtime,随后启动并跟踪 init。
// build 拥有 memory,失败时负责释放。缺失(-1)的 stdio 由 detachStdio 补齐。
func (s *Sentry) launch(stdio [3]int, build func(*asl.Platform, *pgalloc.MemoryFile, [3]int) (*boot.Runtime, error)) error {
	defer closeFDs(stdio[:])
	s.mu.Lock()
	if s.runtime != nil || s.stopping || s.starting {
		s.mu.Unlock()
		return fmt.Errorf("sentry: 容器已启动")
	}
	s.starting = true
	s.mu.Unlock()
	defer func() {
		s.mu.Lock()
		s.starting = false
		s.mu.Unlock()
	}()
	if err := detachStdio(&stdio); err != nil {
		return err
	}
	// platform 在锁内发布:Boss 可经 Binder 并发调用 TrimIdleExecutors。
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
	runtime, err := build(hosted, memory, stdio)
	if err != nil {
		return err
	}
	s.mu.Lock()
	if s.runtime != nil || s.stopping {
		s.mu.Unlock()
		runtime.Close()
		return fmt.Errorf("sentry: 启动竞争")
	}
	// Under the same lock as publishing the runtime, so a concurrent change
	// either is kept here or reaches the published runtime.
	if err := s.applyNetworkLocked(runtime); err != nil {
		s.mu.Unlock()
		runtime.Close()
		return err
	}
	s.runtime, s.status = runtime, hostedpb.ContainerStatus_CONTAINER_CREATED
	s.mu.Unlock()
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

// CheckpointAsync 把运行中的容器内核保存为 imageDir 下的 checkpoint 镜像。
// leaveRunning 为 false 时,镜像落盘后容器内全部进程以 0 退出,与
// runsc checkpoint 的缺省语义相同;写入失败时容器继续运行。
func (s *Sentry) CheckpointAsync(imageDir string, leaveRunning bool, cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		return s.checkpoint(imageDir, leaveRunning)
	})
}

func (s *Sentry) checkpoint(imageDir string, leaveRunning bool) error {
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

func (s *Sentry) PauseAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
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
	})
}

func (s *Sentry) ResumeAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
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
	})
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
type StateSnapshot struct {
	status   hostedpb.ContainerStatus
	exitCode int64
}

// Status 是 hostedpb.ContainerStatus 的数值;gomobile 不传 proto 枚举类型。
func (s *StateSnapshot) Status() int64   { return int64(s.status) }
func (s *StateSnapshot) ExitCode() int64 { return s.exitCode }

// State 回报内核侧的容器状态与退出码。
func (s *Sentry) State() (*StateSnapshot, error) {
	s.mu.Lock()
	status, code := s.status, s.exitCode
	s.mu.Unlock()
	return &StateSnapshot{status: status, exitCode: int64(code)}, nil
}

func (s *Sentry) ReadCgroupControl(controller, groupPath, name string) (string, error) {
	runtime, err := s.current()
	if err != nil {
		return "", err
	}
	return runtime.ReadCgroupControl(controller, groupPath, name)
}

func (s *Sentry) WriteCgroupControl(controller, groupPath, name, value string) error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.WriteCgroupControl(controller, groupPath, name, value)
}

func (s *Sentry) UpdatePidsLimit(limit int64) error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.UpdatePidsLimit(limit)
}

// StopAsync 关停内核 runtime;地址空间随进程消亡(self-termination 兜底)。
func (s *Sentry) StopAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		s.shutdown(nil)
		return nil
	})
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

// WaitDoneAsync resolves when the container stops or StopAsync completes.
func (s *Sentry) WaitDoneAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(ctx context.Context) error {
		select {
		case <-s.done.Done():
			return nil
		case <-ctx.Done():
			return ctx.Err()
		}
	})
}

// TrimIdleExecutorsAsync retires only hosted available subprocesses.
func (s *Sentry) TrimIdleExecutorsAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		s.mu.Lock()
		p := s.platform
		s.mu.Unlock()
		if p != nil {
			p.TrimIdle()
		}
		return nil
	})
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
