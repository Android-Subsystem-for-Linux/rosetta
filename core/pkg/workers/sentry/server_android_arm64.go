//go:build android && arm64

// Package sentry 在 Worker PID 内装配容器唯一的 gVisor 内核。
// 角色对象由 Kotlin 的 ISentry.Stub 经 gomobile 驱动;地址空间经
// ISentrySession(反向通道)向 supervisor 请求。
package sentry

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"log"
	"os"
	"os/signal"
	"path/filepath"
	goruntime "runtime"
	"sync"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/boot"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/platform/systrap"
	workerhost "github.com/LukeXeon/rosetta/core/pkg/workers/host"
	"github.com/LukeXeon/rosetta/core/pkg/workers/proxy"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/cpuid"
	"gvisor.dev/gvisor/pkg/sentry/platform"
)

type Worker struct {
	workerID, containerID, cacheRoot string
	session                          proxy.SentrySessionProxy
	spec                             specs.Spec
	sources                          []workerhost.GoferSource
	host                             *workerhost.Host
	platform                         *systrap.Systrap

	mu           sync.Mutex
	runtime      *boot.Runtime
	status       string
	exitCode     int32
	done         chan struct{}
	doneOnce     sync.Once
	peerLostOnce sync.Once
	stopping     bool
	starting     bool
}

// 挂起排查通道(常驻,不触发即惰性):SIGUSR2 → 全 goroutine 栈写 logcat。
// ART 占用 SIGQUIT(ANR)/SIGUSR1(GC);SIGUSR2 空闲可用(2026-09-30 实证)。
func dumpStacksOnSIGUSR2() {
	ch := make(chan os.Signal, 1)
	signal.Notify(ch, unix.SIGUSR2)
	go func() {
		for range ch {
			systrap.DumpQueues()
			buf := make([]byte, 4<<20)
			n := goruntime.Stack(buf, true)
			log.Printf("SIGUSR2 goroutine 栈转储(%d 字节):\n%s", n, buf[:n])
		}
	}()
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

func sources(spec *specs.Spec) ([]workerhost.GoferSource, error) {
	if spec == nil || spec.Root == nil || !filepath.IsAbs(spec.Root.Path) {
		return nil, fmt.Errorf("sentry: OCI 根路径须为绝对路径")
	}
	result := []workerhost.GoferSource{{Path: spec.Root.Path, ReadOnly: spec.Root.Readonly}}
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
		result = append(result, workerhost.GoferSource{Path: mount.Source, ReadOnly: readOnly})
	}
	return result, nil
}

func cacheDirectory(root, guestRoot string) (string, error) {
	if !filepath.IsAbs(root) || !filepath.IsAbs(guestRoot) {
		return "", fmt.Errorf("sentry: 系统缓存根须为绝对路径")
	}
	revision, err := systemruntime.ReadFile("REVISION")
	if err != nil {
		return "", err
	}
	hash := sha256.Sum256([]byte(string(revision) + "\x00" + guestRoot))
	directory := filepath.Join(root, "x64loader", hex.EncodeToString(hash[:16]))
	if err := os.MkdirAll(directory, 0o1777); err != nil {
		return "", err
	}
	if err := os.Chmod(directory, 0o1777); err != nil {
		return "", err
	}
	return directory, nil
}

// Boot 是 attach 握手的首启语义:按 SpawnParams.specJson 准备平台与
// 文件源,容器进入 created;真正的内核引导(boot.New/Stage/Start)在
// Start 交付 stdio 时发生。
func Boot(workerID, containerID, cacheRoot, specJSON string, session proxy.SentrySessionProxy) (*Worker, error) {
	if workerID == "" || containerID == "" || !filepath.IsAbs(cacheRoot) || specJSON == "" || session == nil {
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
	cache, err := cacheDirectory(cacheRoot, spec.Root.Path)
	if err != nil {
		return nil, err
	}
	srcs = append(srcs, workerhost.GoferSource{Path: cache})
	dumpStacksOnSIGUSR2()
	host, err := workerhost.New(containerID, session)
	if err != nil {
		return nil, err
	}
	// 向客体暴露宿主 HWCAP(白名单见 cpuid.AllowedHWCap1/2)。
	cpuid.Initialize()
	platformImpl, err := systrap.NewHosted(platform.Options{
		DisableSyscallPatching: true, DisableFastPath: true}, host, workerhost.NativeThreadPoolSize(), 0)
	if err != nil {
		return nil, err
	}
	return &Worker{
		workerID: workerID, containerID: containerID, cacheRoot: cacheRoot,
		session: session, spec: spec, sources: srcs, host: host, platform: platformImpl,
		status: "created", done: make(chan struct{}),
	}, nil
}

// SwapSession 是 attach 握手的重认养语义:supervisor 重启后换回新
// 会话(自身与 host 数据面),已运行的内核不动;调用方(Kotlin
// SentryStub)先行校验本进程身份与台账一致。
func (s *Worker) SwapSession(session proxy.SentrySessionProxy) error {
	if session == nil {
		return fmt.Errorf("sentry: 认养会话为空")
	}
	s.mu.Lock()
	s.session = session
	s.mu.Unlock()
	s.host.SwapSession(session)
	return nil
}

// sessionSnapshot 取当前会话;SwapSession 与在途调用不混用同一会话。
func (s *Worker) sessionSnapshot() proxy.SentrySessionProxy {
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.session
}

// Start 启动容器 init:gofer 挂载 + 内核引导 + stdio 落位。
func (s *Worker) Start(stdinFD, stdoutFD, stderrFD int64) error {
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
	runtime, err := boot.New(s.platform, &s.spec, 0)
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
	s.runtime, s.status = runtime, "created"
	s.mu.Unlock()
	if _, err := runtime.Start(); err != nil {
		// Stage 已发布的 runtime 不能永远挂在 created。gofer 连接
		// 和地址空间在当前 sentry 生命周期内清理,由宿主观察终态。
		s.mu.Lock()
		s.status, s.exitCode = "stopped", -1
		s.mu.Unlock()
		s.Stop()
		return err
	}
	s.mu.Lock()
	if !s.stopping {
		s.status = "running"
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
		s.status, s.exitCode = "stopped", code
		session := s.session
		s.mu.Unlock()
		// 容器级映射流量台账(缺页放大比的验收口径)。
		if calls, bytes := systrap.MapTrafficSnapshot(); calls > 0 {
			log.Printf("systrap: 映射流量 calls=%d bytes=%dMB", calls, bytes>>20)
		}
		session.ContainerExited(int64(code))
		// 正常 init 退出也要等执行端停止和死亡哨兵回收,不能先杀
		// System 进程让 Sandbox 把正常结束误判为控制连接突然死亡。
		runtime.Close()
		s.doneOnce.Do(func() { close(s.done) })
	}()
	return nil
}

// attachMounts 把 gofer 源换成 boot 挂载;最后一项是 x64loader 缓存。
func (s *Worker) attachMounts(goferProxy proxy.GoferProxy) ([]boot.GoferMount, error) {
	sourcesJSON, _ := json.Marshal(s.sources)
	reply, err := goferProxy.AttachMounts(string(sourcesJSON))
	if err != nil {
		return nil, err
	}
	var items []struct {
		FD     *int `json:"fd"`
		IsFile bool `json:"isFile"`
	}
	decodeErr := json.Unmarshal([]byte(reply), &items)
	fds := make([]int, 0, len(items))
	for _, item := range items {
		if item.FD != nil && *item.FD >= 0 {
			fds = append(fds, *item.FD)
		}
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
	if len(items) != len(s.sources) {
		return nil, fmt.Errorf("sentry: gofer 挂载数量改变")
	}
	mounts := make([]boot.GoferMount, 0, len(items))
	seen := make(map[int]struct{}, len(items))
	for index, item := range items {
		if item.FD == nil || *item.FD < 0 {
			return nil, fmt.Errorf("sentry: gofer 挂载缺少有效 FD")
		}
		if _, duplicate := seen[*item.FD]; duplicate {
			return nil, fmt.Errorf("sentry: gofer 挂载重复移交 FD")
		}
		seen[*item.FD] = struct{}{}
		mount := boot.GoferMount{FD: *item.FD, IsFile: item.IsFile}
		if index == len(items)-1 {
			mount.InternalDestination = systemruntime.CachePath
		}
		mounts = append(mounts, mount)
	}
	delivered = true
	return mounts, nil
}

func (s *Worker) current() (*boot.Runtime, error) {
	s.mu.Lock()
	defer s.mu.Unlock()
	if s.runtime == nil {
		return nil, fmt.Errorf("sentry: 容器尚未启动")
	}
	return s.runtime, nil
}

func (s *Worker) Pause() error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	if err := runtime.Pause(); err != nil {
		return err
	}
	s.mu.Lock()
	s.status = "paused"
	s.mu.Unlock()
	return nil
}

func (s *Worker) Resume() error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	if err := runtime.Resume(); err != nil {
		return err
	}
	s.mu.Lock()
	s.status = "running"
	s.mu.Unlock()
	return nil
}

func (s *Worker) Signal(signo int64, all bool) error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	return runtime.Signal(int32(signo), all)
}

// State 回报内核侧真相;workerId/containerId 用于 supervisor 恢复对账
// (认养时校验回报身份与台账一致,识破占用槽位的陈旧进程)。
func (s *Worker) State() (string, error) {
	s.mu.Lock()
	status, code := s.status, s.exitCode
	s.mu.Unlock()
	out, _ := json.Marshal(map[string]any{
		"status": status, "exitCode": code,
		"workerId": s.workerID, "containerId": s.containerID,
	})
	return string(out), nil
}

// Exec 在容器内起新进程;退出经监听者通知(不阻塞调用方)。
func (s *Worker) Exec(processJSON string, stdinFD, stdoutFD, stderrFD int64) (*ExecSession, error) {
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
	var process specs.Process
	if err := json.Unmarshal([]byte(processJSON), &process); err != nil {
		return nil, err
	}
	handle, err := runtime.ExecStart(&process, [3]int{stdio[0], stdio[1], stdio[2]})
	if err != nil {
		return nil, err
	}
	session := &ExecSession{done: make(chan int32, 1), handle: handle}
	waitOwnsFDs = true
	go func() {
		defer closeFDs(stdio)
		code, err := handle.Wait()
		if err != nil {
			code = -1
		}
		session.done <- code
		session.fire(code)
	}()
	return session, nil
}

// ExecSession 是 IExecSession 的 Go 端。
type ExecSession struct {
	done      chan int32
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
func (s *Worker) Stop() {
	s.mu.Lock()
	s.stopping = true
	runtime := s.runtime
	if runtime == nil {
		s.status = "stopped"
		s.exitCode = -1
	}
	s.mu.Unlock()
	if runtime != nil {
		runtime.Close()
	}
	s.doneOnce.Do(func() { close(s.done) })
}

// PeerLost 只处理业务上不可替代的文件服务故障。执行端故障由 systrap
// 对应的 subprocess 接收,让 gVisor 决定受影响的客体任务范围。
func (s *Worker) PeerLost(role string) {
	if role == "gofer" {
		s.peerLostOnce.Do(s.Stop)
	}
}

// WaitDone 阻塞至容器停止或 Stop(gomobile 同步调用,Kotlin 在 IO 协程等待)。
func (s *Worker) WaitDone() {
	<-s.done
}
