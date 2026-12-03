//go:build android && arm64

package sentry

import (
	"encoding/json"
	"fmt"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/boot"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"google.golang.org/protobuf/proto"
)

type subcontainerEntry struct {
	spec specs.Spec
}

// CreateSubcontainer stages an additional container inside this running Sentry.
func (s *Sentry) CreateSubcontainer(containerID, specJSON string, rootfs []byte, pidTargetID, ipcTargetID string) error {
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
	s.subcontainers[containerID] = &subcontainerEntry{spec: spec}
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
		s.mu.Lock()
		delete(s.subcontainers, containerID)
		shouldClose := s.status == hostedpb.ContainerStatus_CONTAINER_STOPPED && len(s.subcontainers) == 0
		s.mu.Unlock()
		if shouldClose {
			runtime.Close()
			s.closeTrace()
			s.finish()
		}
		return err
	}
	return nil
}

// StartSubcontainer starts a previously created subcontainer with the given
// stdio descriptors and delivers its exit code to listener.
func (s *Sentry) StartSubcontainer(containerID string, stdinFD, stdoutFD, stderrFD int64, listener ExitListener) error {
	stdio := [3]int{int(stdinFD), int(stdoutFD), int(stderrFD)}
	defer closeFDs(stdio[:])
	runtime, err := s.current()
	if err != nil {
		return err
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
		if listener != nil {
			listener.NotifyExit(int64(code))
		}
	}()
	return nil
}

// DestroySubcontainer tears down a subcontainer and releases its resources.
// If the root container already exited and this was the last subcontainer, the
// Sentry shuts down its kernel and terminates cleanly.
func (s *Sentry) DestroySubcontainer(containerID string) error {
	runtime, err := s.current()
	if err != nil {
		return err
	}
	err = runtime.DestroySubcontainer(containerID)
	s.mu.Lock()
	delete(s.subcontainers, containerID)
	shouldClose := s.status == hostedpb.ContainerStatus_CONTAINER_STOPPED && len(s.subcontainers) == 0
	s.mu.Unlock()
	if shouldClose {
		runtime.Close()
		s.closeTrace()
		s.finish()
	}
	return err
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
