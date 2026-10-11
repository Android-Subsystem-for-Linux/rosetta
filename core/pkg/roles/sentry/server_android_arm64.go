//go:build android && arm64

// Package sentry 在 Sentry PID 内装配容器唯一的 gVisor 内核。
// 角色对象由 Kotlin 的 ISentry.Stub 经 gomobile 驱动;地址空间经
// ISentryHost(反向通道)向 supervisor 请求。
package sentry

import (
	"context"
	"encoding/json"
	"fmt"
	"path/filepath"
	"sync"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/assets"
	hostedhost "github.com/LukeXeon/rosetta/core/pkg/hosted/host"
	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/boot"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/filemetadata"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

type Sentry struct {
	containerID string
	session     proxy.SentryHostProxy
	spec        specs.Spec
	sources     []*hostedpb.MountSource
	host        *hostedhost.Host
	platform    *systrap.Systrap

	mu           sync.Mutex
	runtime      *boot.Runtime
	resources    assets.Resources
	metadata     *filemetadata.Store
	status       hostedpb.ContainerStatus
	exitCode     int32
	done         chan struct{}
	doneOnce     sync.Once
	peerLostOnce sync.Once
	stopping     bool
	starting     bool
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

func sources(spec *specs.Spec) ([]*hostedpb.MountSource, error) {
	if spec == nil || spec.Root == nil || !filepath.IsAbs(spec.Root.Path) {
		return nil, fmt.Errorf("sentry: OCI 根路径须为绝对路径")
	}
	result := []*hostedpb.MountSource{{Path: spec.Root.Path, ReadOnly: spec.Root.Readonly}}
	for _, mount := range spec.Mounts {
		if mount.Type != "bind" {
			continue
		}
		if !filepath.IsAbs(mount.Source) {
			return nil, fmt.Errorf("sentry: bind 源路径须为绝对路径")
		}
		readOnly := false
		for _, option := range mount.Options {
			switch option {
			case "ro":
				readOnly = true
			case "rw":
				readOnly = false
			}
		}
		result = append(result, &hostedpb.MountSource{Path: mount.Source, ReadOnly: readOnly})
	}
	for i := range result {
		result[i].HostUds = spec.Annotations["dev.gvisor.flag.host-uds"]
		result[i].HostFifo = spec.Annotations["dev.gvisor.flag.host-fifo"]
	}
	return result, nil
}

// Boot 是 attach 握手的首启语义:按 fixed OCI spec 准备平台与
// 文件源,容器进入 created;真正的内核引导(boot.New/Stage/Start)在
// Start 交付 stdio 时发生。
func Boot(containerID, cacheRoot, dbFile, specJSON string, session proxy.SentryHostProxy) (*Sentry, error) {
	if containerID == "" || !filepath.IsAbs(cacheRoot) || !filepath.IsAbs(dbFile) || specJSON == "" || session == nil {
		return nil, fmt.Errorf("sentry: 角色参数不完整")
	}
	var spec specs.Spec
	if err := json.Unmarshal([]byte(specJSON), &spec); err != nil {
		return nil, fmt.Errorf("sentry: OCI spec: %w", err)
	}
	srcs, err := sources(&spec)
	if err != nil {
		return nil, err
	}
	resources := assets.New()
	host, err := hostedhost.New(containerID, cacheRoot, dbFile, session, resources)
	if err != nil {
		return nil, err
	}
	metadata, err := filemetadata.Open(dbFile, containerID, resources)
	if err != nil {
		_ = host.Stop(context.Background())
		return nil, err
	}
	// 向客体暴露宿主 HWCAP(白名单见 cpuid.AllowedHWCap1/2)。
	cpuid.Initialize()
	return &Sentry{
		containerID: containerID,
		session:     session, spec: spec, sources: srcs, host: host, resources: resources, metadata: metadata,
		status: hostedpb.ContainerStatus_CONTAINER_CREATED, done: make(chan struct{}),
	}, nil
}

// SwapHost 是 attach 握手的重认养语义:supervisor 重启后换回新
// 会话(自身与 host 数据面),已运行的内核不动;调用方(Kotlin
// SentryStub)先行校验本进程身份与台账一致。
func (s *Sentry) SwapHost(session proxy.SentryHostProxy) error {
	if session == nil {
		return fmt.Errorf("sentry: 认养会话为空")
	}
	s.mu.Lock()
	s.session = session
	s.mu.Unlock()
	s.host.SwapHost(session)
	return nil
}

// sessionSnapshot 取当前会话;SwapHost 与在途调用不混用同一会话。
func (s *Sentry) sessionSnapshot() proxy.SentryHostProxy {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.session
}

// Start 启动容器 init:gofer 挂载 + 内核引导 + stdio 落位。
func (s *Sentry) Start(stdinFD, stdoutFD, stderrFD int64) error {
	stdio := []int{int(stdinFD), int(stdoutFD), int(stderrFD)}
	defer closeFDs(stdio)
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
	goferProxy, err := s.sessionSnapshot().SpawnGofer()
	if err != nil {
		return err
	}
	mounts, err := s.attachMounts(goferProxy)
	if err != nil {
		return err
	}
	// Stage 自己复制连接,入向 Binder/gomobile 移交的原件在所有路径
	// 归还;错误时也让 gofer 及时观察到最后一份连接关闭。
	mountFDs := make([]int, 0, len(mounts))
	for _, mount := range mounts {
		mountFDs = append(mountFDs, mount.FD)
	}
	defer closeFDs(mountFDs)
	// platform 在锁内发布:Supervisor 可经 Binder 并发调用 TrimIdleExecutors。
	s.mu.Lock()
	hosted := s.platform
	s.mu.Unlock()
	if hosted == nil {
		hosted, err = systrap.NewHosted(platform.Options{
			DisableSyscallPatching: true}, s.host, hostedhost.NativeThreadPoolSize(), 0)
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
	runtime, err := boot.New(hosted, &s.spec, 0, memory, s.resources, s.metadata)
	if err != nil {
		return err
	}
	if err := runtime.Stage(s.containerID, mounts, [3]int{stdio[0], stdio[1], stdio[2]}); err != nil {
		runtime.Close()
		return err
	}
	s.mu.Lock()
	if s.runtime != nil || s.stopping {
		s.mu.Unlock()
		runtime.Close()
		return fmt.Errorf("sentry: 启动竞争")
	}
	s.runtime, s.status = runtime, hostedpb.ContainerStatus_CONTAINER_CREATED
	s.mu.Unlock()
	if _, err := runtime.Start(); err != nil {
		// Stage 已发布的 runtime 不能永远挂在 created。gofer 连接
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
		session := s.session
		s.mu.Unlock()
		// 容器级映射流量台账(缺页放大比的验收口径)。
		session.ContainerExited(int64(code))
		// 正常 init 退出也要等执行端停止和死亡哨兵回收,不能先杀
		// sentry 进程让 executor 把正常结束误判为控制连接突然死亡。
		runtime.Close()
		_ = s.host.Stop(context.Background())
		s.doneOnce.Do(func() { close(s.done) })
	}()
	return nil
}

// attachMounts 把根与 OCI bind 源换成 boot 挂载。
func (s *Sentry) attachMounts(goferProxy proxy.GoferProxy) ([]boot.GoferMount, error) {
	request, err := proto.Marshal(&hostedpb.MountBatchRequest{Sources: s.sources})
	if err != nil {
		return nil, fmt.Errorf("sentry: gofer 挂载请求: %w", err)
	}
	reply, err := goferProxy.AttachMounts(request)
	if err != nil {
		return nil, err
	}
	var delivery hostedpb.LocalMountDelivery
	decodeErr := proto.Unmarshal(reply, &delivery)
	fds := make([]int, 0, len(delivery.LocalFd))
	for _, fd := range delivery.LocalFd {
		fds = append(fds, int(fd))
	}
	delivered := false
	defer func() {
		if !delivered {
			closeFDs(fds)
		}
	}()
	if decodeErr != nil {
		return nil, fmt.Errorf("sentry: gofer 挂载回包: %w", decodeErr)
	}
	if len(fds) != len(s.sources) {
		return nil, fmt.Errorf("sentry: gofer 挂载 FD 数量改变: got=%d want=%d", len(fds), len(s.sources))
	}
	metadata := delivery.GetMetadata().GetMounts()
	if len(metadata) != len(s.sources) {
		return nil, fmt.Errorf("sentry: gofer 挂载 metadata 数量改变: got=%d want=%d", len(metadata), len(s.sources))
	}
	mounts := make([]boot.GoferMount, 0, len(fds))
	seen := make(map[int]struct{}, len(fds))
	for index, fd := range fds {
		if fd < 0 {
			return nil, fmt.Errorf("sentry: gofer 挂载缺少有效 FD")
		}
		if _, duplicate := seen[fd]; duplicate {
			return nil, fmt.Errorf("sentry: gofer 挂载重复移交 FD")
		}
		seen[fd] = struct{}{}
		mount := boot.GoferMount{FD: fd, IsFile: metadata[index].GetIsFile()}
		mounts = append(mounts, mount)
	}
	delivered = true
	return mounts, nil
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
	process := specs.Process{
		User: specs.User{UID: 0, GID: 0},
		Args: request.Argv, Env: []string{"PATH=/bin"}, Cwd: "/",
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
	s.mu.Unlock()
	if hosted != nil {
		hosted.BeginHostedShutdown()
	}
	if runtime != nil {
		runtime.Close()
	}
	if hosted != nil {
		hosted.FinishHostedShutdown()
	}
	if s.host != nil {
		_ = s.host.Stop(context.Background())
	}
	if s.metadata != nil {
		_ = s.metadata.Close()
	}
	s.doneOnce.Do(func() { close(s.done) })
}

// PeerLost 只处理业务上不可替代的文件服务故障。执行端故障由 systrap
// 对应的 subprocess 接收,让 gVisor 决定受影响的客体任务范围。
func (s *Sentry) PeerLost(role string) {
	if role == "gofer" {
		s.peerLostOnce.Do(s.Stop)
	}
}

// WaitDone 阻塞至容器停止或 Stop(gomobile 同步调用,Kotlin 在 IO 协程等待)。
func (s *Sentry) WaitDone() {
	<-s.done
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
