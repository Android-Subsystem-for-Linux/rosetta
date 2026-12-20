//go:build android && arm64

package sentry

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"path"
	"strings"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/boot"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/protobuf/proto"
	"gvisor.dev/gvisor/runsc/specutils"
)

// ExecSessionCompletion receives the started ExecSession from Sentry.ExecAsync.
type ExecSessionCompletion interface {
	Resolve(value *ExecSession)
	Reject(msg string, canceled bool)
}

// ExecAsync 在容器内起新进程;调用方经 ExecSession.WaitExitAsync 等待退出码。
func (s *Sentry) ExecAsync(
	containerID string,
	encoded []byte,
	stdinFD, stdoutFD, stderrFD int64,
	cb ExecSessionCompletion,
) goasync.CancelHandle {
	encodedCopy := bytes.Clone(encoded)
	return goasync.Run(cb.Resolve, cb.Reject, func(context.Context) (*ExecSession, error) {
		return s.exec(containerID, encodedCopy, stdinFD, stdoutFD, stderrFD)
	})
}

func (s *Sentry) exec(containerID string, encoded []byte, stdinFD, stdoutFD, stderrFD int64) (*ExecSession, error) {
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
	session := &ExecSession{
		handle: handle,
		done:   make(chan struct{}),
	}
	go func() {
		code, err := handle.Wait()
		if err != nil {
			code = -1
		}
		session.exitCode = code
		close(session.done)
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
	handle   *boot.ExecHandle
	done     chan struct{}
	exitCode int32
}

// Signal 向该 exec 进程投递信号;进程已退出时报错。
func (s *ExecSession) Signal(signo int64) error {
	return s.handle.Signal(int32(signo))
}

// SignalForeground 向该 exec 终端的前台进程组投递信号。
func (s *ExecSession) SignalForeground(signo int64) error {
	return s.handle.SignalForeground(int32(signo))
}

// WaitExitAsync resolves with the exec process exit code once it terminates.
func (s *ExecSession) WaitExitAsync(cb goasync.Int64Completion) goasync.CancelHandle {
	return goasync.RunInt64(cb, func(ctx context.Context) (int64, error) {
		select {
		case <-s.done:
			return int64(s.exitCode), nil
		case <-ctx.Done():
			return 0, ctx.Err()
		}
	})
}
