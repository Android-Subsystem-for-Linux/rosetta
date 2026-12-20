package main

import (
	"context"
	"fmt"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/host"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/proxy"
)

type session struct {
	ctx      context.Context
	peer     string
	logPath  string
	exited   chan int64
	mu       sync.Mutex
	children []*spawnedPeer
	serial   uint64
}

func (s *session) SpawnExecutorAsync(_ int64, cb proxy.SpawnedExecutorCompletion) goasync.CancelHandle {
	return goasync.Run(cb.Resolve, cb.Reject, func(context.Context) (proxy.SpawnedExecutor, error) {
		s.mu.Lock()
		s.serial++
		id := fmt.Sprintf("test-executor-%d", s.serial)
		peer := &spawnedPeer{
			id:        id,
			transport: newPacketTransport(s.ctx, s.peer),
		}
		s.children = append(s.children, peer)
		s.mu.Unlock()
		return peer, nil
	})
}

func (*session) openTransport(executor proxy.SpawnedExecutor) (hostedhost.ExecutorTransport, error) {
	peer, ok := executor.(*spawnedPeer)
	if !ok {
		return nil, fmt.Errorf("unexpected hosted test executor type %T", executor)
	}
	return peer.transport, nil
}

func (*session) EnsureSingletonAsync(tradeKey string, cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		return fmt.Errorf("hosted-tests: singleton trade %q unsupported in standalone probe", tradeKey)
	})
}

func (s *session) ContainerExited(code int64) { s.exited <- code }

func (s *session) close() []childResult {
	s.mu.Lock()
	children := s.children
	s.children = nil
	s.mu.Unlock()
	var results []childResult
	for _, child := range children {
		p := child.transport.currentProcess()
		if p == nil {
			continue
		}
		_ = p.rpc.file.Close()
		<-p.done
		results = append(results, childResult{PID: p.command.Process.Pid, Exit: fmt.Sprint(p.err)})
	}
	return results
}
