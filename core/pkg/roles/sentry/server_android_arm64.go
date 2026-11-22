//go:build android && arm64

// Package sentry 在 Sentry PID 内装配容器唯一的 gVisor 内核。
// 角色对象由 Kotlin 的 ISentry.Stub 经 gomobile 驱动;地址空间经
// ISentryHost(反向通道)向 supervisor 请求。
package sentry

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"strconv"
	"strings"
	"sync"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/assets"
	hostedhost "github.com/LukeXeon/rosetta/core/pkg/hosted/host"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/boot"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/sentry/pgalloc"
	"gvisor.dev/gvisor/pkg/sentry/platform"
	"gvisor.dev/gvisor/runsc/specutils"
)

const (
	// checkpointImage is the statefile inside a checkpoint directory, as in runsc.
	checkpointImage  = "checkpoint.img"
	checkpointBuffer = 1 << 20
	metadataCapacity = "rosetta.logical-capacity"
)

type Sentry struct {
	containerID string
	spec        specs.Spec
	sources     boot.Sources
	host        *hostedhost.Host
	platform    *systrap.Systrap

	mu        sync.Mutex
	runtime   *boot.Runtime
	resources assets.Resources
	dataDir   string
	status    hostedpb.ContainerStatus
	exitCode  int32
	done      context.Context
	finish    context.CancelFunc
	stopping  bool
	starting  bool
	trace     *traceCapture   // protected by mu
	network   []networkChange // protected by mu; kept until the kernel exists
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
	host := hostedhost.New(process, apk)
	if apk != nil {
		// Mounted APK resources must follow the current Supervisor after adoption.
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

// SwapHost reconnects the running Sentry to the Supervisor after adoption.
func (s *Sentry) SwapHost(session proxy.SentryHostProxy) error {
	if session == nil {
		return fmt.Errorf("sentry: 认养会话为空")
	}
	s.host.SwapHost(session)
	return nil
}

// Start 启动容器 init:decorfs 挂载 + 内核引导 + stdio 落位。
func (s *Sentry) Start(stdinFD, stdoutFD, stderrFD int64) error {
	return s.launch([3]int{int(stdinFD), int(stdoutFD), int(stderrFD)}, func(hosted *systrap.Systrap, memory *pgalloc.MemoryFile, stdio [3]int) (*boot.Runtime, error) {
		runtime, err := boot.New(hosted, &s.spec, 0, memory, s.resources, s.dataDir, s.sources)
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

// Restore 从 imageDir 的 checkpoint 重建内核并继续运行;stdio 成为恢复后
// init 的标准输入输出。OCI root/mounts 必须与 checkpoint 时相同。
func (s *Sentry) Restore(imageDir string, stdinFD, stdoutFD, stderrFD int64) error {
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
	return s.launch(stdio, func(hosted *systrap.Systrap, memory *pgalloc.MemoryFile, stdio [3]int) (*boot.Runtime, error) {
		runtime, err := boot.Restore(hosted, &s.spec, memory, s.resources, s.dataDir, s.sources, image, stdio)
		if err != nil {
			// LoadFrom may leave a partial object graph that cannot be released.
			// Stop wakes WaitDone so the Worker terminates its hosting process.
			s.Stop()
		}
		return runtime, err
	})
}

// launch 建立平台与 MemoryFile,由 build 装配 runtime,随后启动并跟踪 init。
// build 拥有 memory,失败时负责释放。缺失(-1)的 stdio 由 detachStdio 补齐。
func (s *Sentry) launch(stdio [3]int, build func(*systrap.Systrap, *pgalloc.MemoryFile, [3]int) (*boot.Runtime, error)) error {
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
	// platform 在锁内发布:Supervisor 可经 Binder 并发调用 TrimIdleExecutors。
	s.mu.Lock()
	hosted := s.platform
	s.mu.Unlock()
	var err error
	if hosted == nil {
		hosted, err = systrap.NewHosted(platform.Options{}, s.host, hostedhost.NativeThreadPoolSize(), 0)
		if err != nil {
			return err
		}
		s.mu.Lock()
		s.platform = hosted
		s.mu.Unlock()
	}
	memory, err := s.host.NewMemoryFile("rosetta-sentry-memory")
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
		s.Stop()
		return err
	}
	s.mu.Lock()
	if !s.stopping {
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
		s.mu.Unlock()
		s.host.ContainerExited(int64(code))
		// 正常 init 退出也要等执行端停止和死亡哨兵回收,不能先杀
		// sentry 进程让 executor 把正常结束误判为控制连接突然死亡。
		runtime.Close()
		s.closeTrace()
		s.finish()
	}()
	return nil
}

// Checkpoint 把运行中的容器内核保存为 imageDir 下的 checkpoint 镜像。
// leaveRunning 为 false 时,镜像落盘后容器内全部进程以 0 退出,与
// runsc checkpoint 的缺省语义相同;写入失败时容器继续运行。
func (s *Sentry) Checkpoint(imageDir string, leaveRunning bool) error {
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

func (s *Sentry) Pause() error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	if err := runtime.Pause(); err != nil {
		return err
	}
	s.mu.Lock()
	s.status = hostedpb.ContainerStatus_CONTAINER_PAUSED
	s.mu.Unlock()
	return nil
}

func (s *Sentry) Resume() error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	if err := runtime.Resume(); err != nil {
		return err
	}
	s.mu.Lock()
	s.status = hostedpb.ContainerStatus_CONTAINER_RUNNING
	s.mu.Unlock()
	return nil
}

func (s *Sentry) Signal(signo int64, all bool) error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.Signal(int32(signo), all)
}

// StateSnapshot 是一次状态查询的只读结果,不引用可变运行状态。
type StateSnapshot struct {
	status          hostedpb.ContainerStatus
	exitCode        int64
	containerID     string
	logicalCapacity int64
}

// Status 是 hostedpb.ContainerStatus 的数值;gomobile 不传 proto 枚举类型。
func (s *StateSnapshot) Status() int64          { return int64(s.status) }
func (s *StateSnapshot) ExitCode() int64        { return s.exitCode }
func (s *StateSnapshot) ContainerID() string    { return s.containerID }
func (s *StateSnapshot) LogicalCapacity() int64 { return s.logicalCapacity }

// State 回报内核侧真相;containerId is the cache/kernel partition
// (认养时校验回报身份与台账一致,识破占用槽位的陈旧进程)。
func (s *Sentry) State() (*StateSnapshot, error) {
	s.mu.Lock()
	status, code := s.status, s.exitCode
	s.mu.Unlock()
	return &StateSnapshot{
		status: status, exitCode: int64(code),
		containerID: s.containerID, logicalCapacity: int64(s.host.LogicalCapacity()),
	}, nil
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

// Exec 在容器内起新进程;退出经监听者通知(不阻塞调用方)。
func (s *Sentry) Exec(encoded []byte, stdinFD, stdoutFD, stderrFD int64) (*ExecSession, error) {
	stdio := []int{int(stdinFD), int(stdoutFD), int(stderrFD)}
	waitOwnsFDs := false
	defer func() {
		if !waitOwnsFDs {
			closeFDs(stdio)
		}
	}()
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	var request hostedpb.ExecRequest
	if err := proto.Unmarshal(encoded, &request); err != nil {
		return nil, err
	}
	process := *s.spec.Process
	process.Args = request.Argv
	if request.Cwd != "" {
		if !path.IsAbs(request.Cwd) || strings.ContainsRune(request.Cwd, 0) {
			return nil, fmt.Errorf("sentry: 无效的 exec 工作目录 %q", request.Cwd)
		}
		process.Cwd = request.Cwd
	}
	if len(request.Env) != 0 {
		for _, entry := range request.Env {
			if strings.IndexByte(entry, '=') <= 0 || strings.ContainsRune(entry, 0) {
				return nil, fmt.Errorf("sentry: 无效的 exec 环境变量，须为名称=值")
			}
		}
		process.Env, err = specutils.ResolveEnvs(process.Env, request.Env)
		if err != nil {
			return nil, err
		}
	}
	handle, err := runtime.ExecStart(&process, [3]int{stdio[0], stdio[1], stdio[2]})
	if err != nil {
		return nil, err
	}
	session := &ExecSession{handle: handle}
	waitOwnsFDs = true
	go func() {
		defer closeFDs(stdio)
		code, err := handle.Wait()
		if err != nil {
			code = -1
		}
		session.fire(code)
	}()
	return session, nil
}

// ExecSession 是 IExecSession 的 Go 端。
type ExecSession struct {
	handle    *boot.ExecHandle
	mu        sync.Mutex
	listeners []ExitListener
	fired     bool
	lastCode  int32
}

// Signal 向 exec 进程组投递信号(Ctrl-C 转发);进程已退出时报错,
// 调用方按弱保证忽略。
func (s *ExecSession) Signal(signo int64) error {
	return s.handle.Signal(int32(signo))
}

// ExitListener 由 Kotlin 的 IExecSession.Stub 实现。
type ExitListener interface {
	NotifyExit(code int64)
}

func (s *ExecSession) AddExitListener(l ExitListener) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.fired {
		go l.NotifyExit(int64(s.lastCode))
		return
	}
	s.listeners = append(s.listeners, l)
}

func (s *ExecSession) fire(code int32) {
	s.mu.Lock()
	s.fired = true
	s.lastCode = code
	listeners := s.listeners
	s.listeners = nil
	s.mu.Unlock()
	for _, l := range listeners {
		l.NotifyExit(int64(code))
	}
}

// Stop 关停内核 runtime;地址空间随进程消亡(self-termination 兜底)。
func (s *Sentry) Stop() {
	s.mu.Lock()
	s.stopping = true
	runtime, hosted := s.runtime, s.platform
	if runtime == nil {
		s.status = hostedpb.ContainerStatus_CONTAINER_STOPPED
		s.exitCode = -1
	}
	pending := s.network
	s.network = nil
	s.mu.Unlock()
	releaseNetwork(pending)
	if hosted != nil {
		hosted.BeginHostedShutdown()
	}
	if runtime != nil {
		runtime.Close()
	}
	if hosted != nil {
		hosted.FinishHostedShutdown()
	}
	s.closeTrace()
	s.finish()
}

// WaitDone 阻塞至容器停止或 Stop(gomobile 同步调用,Kotlin 在 IO 协程等待)。
func (s *Sentry) WaitDone() {
	<-s.done.Done()
}

// TrimIdleExecutors retires only hosted available subprocesses.
func (s *Sentry) TrimIdleExecutors() {
	s.mu.Lock()
	p := s.platform
	s.mu.Unlock()
	if p != nil {
		p.TrimHostedIdle()
	}
}

// ExecutorUsage is queried only for management snapshots, not on borrow/return.
func (s *Sentry) ExecutorUsage() ([]byte, error) {
	s.mu.Lock()
	p := s.platform
	s.mu.Unlock()
	var values map[string]hostedpb.ExecutorPhase
	if p != nil {
		values = p.HostedExecutorUsage()
	}
	snapshot := &hostedpb.ExecutorUsageSnapshot{
		Executors: make([]*hostedpb.ExecutorUsageEntry, 0, len(values)),
	}
	for workerID, phase := range values {
		if phase == hostedpb.ExecutorPhase_UNSPECIFIED {
			return nil, fmt.Errorf("sentry: executor %q 的状态无效", workerID)
		}
		snapshot.Executors = append(snapshot.Executors, &hostedpb.ExecutorUsageEntry{
			WorkerId: workerID, Phase: phase,
		})
	}
	return proto.Marshal(snapshot)
}
