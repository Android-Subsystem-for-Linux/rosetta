package main

import (
	"context"
	"fmt"
	"os"
	"strconv"
	"sync"

	"github.com/LukeXeon/rosetta/core/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

type session struct {
	ctx      context.Context
	peer     string
	dataDir  string
	logPath  string
	exited   chan int64
	mu       sync.Mutex
	children []*process
	serial   uint64
}

func (s *session) SpawnAddressSpace(config []byte, memory, control, kill int64) (proxy.AddressSpaceProxy, error) {
	var inherited []*os.File
	defer func() {
		for _, file := range inherited {
			_ = file.Close()
		}
	}()
	for _, borrowed := range []int64{memory, control, kill} {
		fd, err := unix.FcntlInt(uintptr(borrowed), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			return nil, err
		}
		inherited = append(inherited, os.NewFile(uintptr(fd), "hosted-inherited"))
	}
	p, err := spawn(s.ctx, s.peer, []string{strconv.Itoa(os.Getuid()), s.dataDir}, inherited)
	if err != nil {
		return nil, err
	}
	ready, fds, err := p.rpc.exchange(config, nil)
	closeFDs(fds)
	if err != nil || len(fds) != 0 {
		p.abort()
		if err == nil {
			err = fmt.Errorf("unexpected Ready FD")
		}
		return nil, err
	}
	s.mu.Lock()
	s.serial++
	id := fmt.Sprintf("test-executor-%d", s.serial)
	s.children = append(s.children, p)
	s.mu.Unlock()
	return &addressSpace{process: p, id: id, ready: ready}, nil
}

func (s *session) SpawnGofer() (proxy.GoferProxy, error) {
	binary, err := os.Executable()
	if err != nil {
		return nil, err
	}
	p, err := spawn(s.ctx, binary, []string{"-role=gofer", "-data-dir=" + s.dataDir, "-log=" + s.logPath}, nil)
	if err != nil {
		return nil, err
	}
	s.mu.Lock()
	s.children = append(s.children, p)
	s.mu.Unlock()
	return &goferProxy{process: p}, nil
}

func (s *session) ContainerExited(code int64) { s.exited <- code }

func (s *session) close() []childResult {
	s.mu.Lock()
	children := s.children
	s.children = nil
	s.mu.Unlock()
	var results []childResult
	for _, child := range children {
		_ = child.rpc.file.Close()
		<-child.done
		results = append(results, childResult{PID: child.command.Process.Pid, Exit: fmt.Sprint(child.err)})
	}
	return results
}
