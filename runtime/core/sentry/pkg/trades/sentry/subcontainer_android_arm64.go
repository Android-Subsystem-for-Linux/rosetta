//go:build android && arm64

package sentry

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"sync"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/sentry/boot"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/protobuf/proto"
)

type subcontainerEntry struct {
	spec     specs.Spec
	done     chan struct{}
	once     sync.Once
	exitCode int32
}

func (e *subcontainerEntry) finish(code int32) {
	e.once.Do(func() {
		e.exitCode = code
		close(e.done)
	})
}

// CreateSubcontainerAsync stages an additional container inside this running Sentry.
func (s *Sentry) CreateSubcontainerAsync(
	containerID, specJSON string,
	rootfs []byte,
	pidTargetID, ipcTargetID string,
	cb goasync.VoidCompletion,
) goasync.CancelHandle {
	rootfsCopy := bytes.Clone(rootfs)
	return goasync.RunVoid(cb, func(context.Context) error {
		return s.createSubcontainer(containerID, specJSON, rootfsCopy, pidTargetID, ipcTargetID)
	})
}

func (s *Sentry) createSubcontainer(containerID, specJSON string, rootfs []byte, pidTargetID, ipcTargetID string) error {
	if containerID == "" || specJSON == "" {
		return fmt.Errorf("sentry: 子容器参数不完整")
	}
	runtime, err := s.current()
	if err != nil {
		return err
	}
	var spec specs.Spec
	if err := json.Unmarshal([]byte(specJSON), &spec); err != nil {
		return fmt.Errorf("sentry: 子容器 %q OCI spec: %w", containerID, err)
	}
	var mounts hostedpb.Rootfs
	if err := proto.Unmarshal(rootfs, &mounts); err != nil {
		return fmt.Errorf("sentry: 子容器 %q rootfs: %w", containerID, err)
	}
	srcs, err := boot.SourcesForSpec(&spec, &mounts)
	if err != nil {
		return err
	}
	s.mu.Lock()
	if s.stopping {
		s.mu.Unlock()
		return fmt.Errorf("sentry: 容器已停止")
	}
	if containerID == s.containerID || s.subcontainers[containerID] != nil {
		s.mu.Unlock()
		return fmt.Errorf("sentry: 子容器 %q 已存在", containerID)
	}
	if s.subcontainers == nil {
		s.subcontainers = make(map[string]*subcontainerEntry)
	}
	entry := &subcontainerEntry{spec: spec, done: make(chan struct{})}
	s.subcontainers[containerID] = entry
	s.mu.Unlock()

	if pidTargetID == s.containerID {
		pidTargetID = runtime.ID
	}
	if ipcTargetID == s.containerID {
		ipcTargetID = runtime.ID
	}
	err = runtime.CreateSubcontainer(containerID, &spec, srcs, boot.SubcontainerOptions{
		SharePID: pidTargetID,
		ShareIPC: ipcTargetID,
	})
	if err != nil {
		entry.finish(-1)
		s.mu.Lock()
		delete(s.subcontainers, containerID)
		shouldClose := s.status == hostedpb.ContainerStatus_CONTAINER_STOPPED && len(s.subcontainers) == 0
		if shouldClose {
			s.stopping = true
		}
		s.mu.Unlock()
		if shouldClose {
			s.shutdown(runtime)
		}
		return err
	}
	return nil
}

// StartSubcontainerAsync starts a previously created subcontainer with the given
// stdio descriptors; callers observe its exit via WaitSubcontainerAsync.
func (s *Sentry) StartSubcontainerAsync(
	containerID string,
	stdinFD, stdoutFD, stderrFD int64,
	cb goasync.VoidCompletion,
) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		return s.startSubcontainer(containerID, stdinFD, stdoutFD, stderrFD)
	})
}

func (s *Sentry) startSubcontainer(containerID string, stdinFD, stdoutFD, stderrFD int64) error {
	stdio := [3]int{int(stdinFD), int(stdoutFD), int(stderrFD)}
	defer closeFDs(stdio[:])
	runtime, err := s.current()
	if err != nil {
		return err
	}
	s.mu.Lock()
	entry := s.subcontainers[containerID]
	s.mu.Unlock()
	if entry == nil {
		return fmt.Errorf("sentry: 子容器 %q 不存在", containerID)
	}
	if err := detachStdio(&stdio); err != nil {
		return err
	}
	if _, err := runtime.StartSubcontainer(containerID, stdio); err != nil {
		return err
	}
	go func() {
		code, err := runtime.WaitContainer(containerID)
		if err != nil {
			code = -1
		}
		entry.finish(code)
	}()
	return nil
}

// WaitSubcontainerAsync resolves with the subcontainer's exit code once it exits.
func (s *Sentry) WaitSubcontainerAsync(containerID string, cb goasync.Int64Completion) goasync.CancelHandle {
	return goasync.RunInt64(cb, func(ctx context.Context) (int64, error) {
		s.mu.Lock()
		entry := s.subcontainers[containerID]
		s.mu.Unlock()
		if entry == nil {
			return -1, fmt.Errorf("sentry: 子容器 %q 不存在", containerID)
		}
		select {
		case <-entry.done:
			return int64(entry.exitCode), nil
		case <-ctx.Done():
			return -1, ctx.Err()
		case <-s.done.Done():
			return -1, nil
		}
	})
}

// DestroySubcontainerAsync tears down a subcontainer and releases its resources.
// If the root container already exited and this was the last subcontainer, the
// Sentry shuts down its kernel and terminates cleanly.
func (s *Sentry) DestroySubcontainerAsync(containerID string, cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		runtime, err := s.current()
		if err != nil {
			return err
		}
		err = runtime.DestroySubcontainer(containerID)
		s.mu.Lock()
		entry := s.subcontainers[containerID]
		delete(s.subcontainers, containerID)
		shouldClose := s.status == hostedpb.ContainerStatus_CONTAINER_STOPPED && len(s.subcontainers) == 0
		if shouldClose {
			s.stopping = true
		}
		s.mu.Unlock()
		if entry != nil {
			entry.finish(-1)
		}
		if shouldClose {
			s.shutdown(runtime)
		}
		return err
	})
}

func (s *Sentry) specForContainer(containerID string) (*specs.Spec, error) {
	if containerID == "" || containerID == s.containerID {
		return &s.spec, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	entry := s.subcontainers[containerID]
	if entry == nil {
		return nil, fmt.Errorf("sentry: 容器 %q 不存在", containerID)
	}
	return &entry.spec, nil
}
