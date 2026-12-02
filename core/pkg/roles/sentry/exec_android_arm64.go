//go:build android && arm64

package sentry

import (
	"encoding/json"
	"fmt"
	"path"
	"strings"
	"sync"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/boot"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/runsc/specutils"
)

// Exec 在容器内起新进程;退出经监听者通知(不阻塞调用方)。
func (s *Sentry) Exec(containerID string, encoded []byte, stdinFD, stdoutFD, stderrFD int64) (*ExecSession, error) {
	stdio := []int{int(stdinFD), int(stdoutFD), int(stderrFD)}
	defer closeFDs(stdio)
	runtime, err := s.current()
	if err != nil {
		return nil, err
	}
	var request hostedpb.ExecRequest
	if err := proto.Unmarshal(encoded, &request); err != nil {
		return nil, err
	}
	process, err := s.execProcess(containerID, &request)
	if err != nil {
		return nil, err
	}
	handle, err := runtime.ExecStartFor(s.runtimeContainerID(runtime, containerID), process, [3]int{stdio[0], stdio[1], stdio[2]})
	if err != nil {
		return nil, err
	}
	session := &ExecSession{handle: handle}
	go func() {
		code, err := handle.Wait()
		if err != nil {
			code = -1
		}
		session.fire(code)
	}()
	return session, nil
}

// execProcess returns the OCI process of an exec request: a copy of the
// container's process with the overrides applied, or the given process.
func (s *Sentry) execProcess(containerID string, request *hostedpb.ExecRequest) (*specs.Process, error) {
	switch source := request.Process.(type) {
	case *hostedpb.ExecRequest_Overrides:
		spec, err := s.specForContainer(containerID)
		if err != nil {
			return nil, err
		}
		overrides := source.Overrides
		process := *spec.Process
		process.Args = overrides.Argv
		if overrides.Cwd != "" {
			if !path.IsAbs(overrides.Cwd) || strings.ContainsRune(overrides.Cwd, 0) {
				return nil, fmt.Errorf("sentry: 无效的 exec 工作目录 %q", overrides.Cwd)
			}
			process.Cwd = overrides.Cwd
		}
		if len(overrides.Env) != 0 {
			for _, entry := range overrides.Env {
				if strings.IndexByte(entry, '=') <= 0 || strings.ContainsRune(entry, 0) {
					return nil, fmt.Errorf("sentry: 无效的 exec 环境变量，须为名称=值")
				}
			}
			var err error
			if process.Env, err = specutils.ResolveEnvs(process.Env, overrides.Env); err != nil {
				return nil, err
			}
		}
		return &process, nil
	case *hostedpb.ExecRequest_ProcessJson:
		var process specs.Process
		if err := json.Unmarshal([]byte(source.ProcessJson), &process); err != nil {
			return nil, fmt.Errorf("sentry: 解析 exec 的 OCI process: %w", err)
		}
		if !path.IsAbs(process.Cwd) {
			return nil, fmt.Errorf("sentry: exec 的工作目录 %q 不是绝对路径", process.Cwd)
		}
		return &process, nil
	default:
		return nil, fmt.Errorf("sentry: exec 请求缺少进程")
	}
}

// ExecSession 是 IExecSession 的 Go 端。
type ExecSession struct {
	handle    *boot.ExecHandle
	mu        sync.Mutex
	listeners []ExitListener
	fired     bool
	lastCode  int32
}

// Signal 向该 exec 进程投递信号;进程已退出时报错。
func (s *ExecSession) Signal(signo int64) error {
	return s.handle.Signal(int32(signo))
}

// SignalForeground 向该 exec 终端的前台进程组投递信号。
func (s *ExecSession) SignalForeground(signo int64) error {
	return s.handle.SignalForeground(int32(signo))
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
