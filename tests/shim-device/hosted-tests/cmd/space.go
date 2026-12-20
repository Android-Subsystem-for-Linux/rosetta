package main

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"os"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"golang.org/x/sys/unix"
)

type spawnedPeer struct {
	id        string
	transport *packetTransport
}

func (p *spawnedPeer) ID() string      { return p.id }
func (*spawnedPeer) TakeBinder() int64 { return 0 }

func (p *spawnedPeer) DetachAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		return p.transport.currentProcess().detach()
	})
}

func (p *spawnedPeer) AbortAsync(cb goasync.VoidCompletion) goasync.CancelHandle {
	return goasync.RunVoid(cb, func(context.Context) error {
		p.transport.currentProcess().abort()
		return nil
	})
}

type packetTransport struct {
	ctx  context.Context
	peer string

	mu       sync.Mutex
	proc     *process
	doneOnce sync.Once
	done     chan struct{}
}

func newPacketTransport(ctx context.Context, peer string) *packetTransport {
	return &packetTransport{
		ctx:  ctx,
		peer: peer,
		done: make(chan struct{}),
	}
}

func (t *packetTransport) currentProcess() *process {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.proc
}

func (t *packetTransport) Attach(config []byte, memoryFD, killFD int) ([]byte, int, int, error) {
	var inherited []*os.File
	defer func() {
		for _, file := range inherited {
			_ = file.Close()
		}
	}()
	for _, borrowed := range []int{memoryFD, killFD} {
		fd, err := unix.FcntlInt(uintptr(borrowed), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			return nil, -1, -1, err
		}
		inherited = append(inherited, os.NewFile(uintptr(fd), "hosted-inherited"))
	}
	p, err := spawn(t.ctx, t.peer, inherited)
	if err != nil {
		return nil, -1, -1, err
	}
	t.mu.Lock()
	t.proc = p
	t.mu.Unlock()
	go func() {
		<-p.done
		t.Cancel()
	}()

	ready, fds, err := p.rpc.exchange(config, nil)
	if err != nil {
		closeFDs(fds)
		return nil, -1, -1, err
	}
	if len(fds) != 2 {
		closeFDs(fds)
		return nil, -1, -1, fmt.Errorf("expected 2 procfs FDs in attach reply, got %d", len(fds))
	}
	return ready, fds[0], fds[1], nil
}

func (t *packetTransport) CreateThread(threadID uint32, interruptFD int) (int32, error) {
	p := t.currentProcess()
	if p == nil {
		return 0, errors.New("hosted peer not attached")
	}
	packet := make([]byte, 5)
	packet[0] = 1
	binary.LittleEndian.PutUint32(packet[1:], threadID)
	reply, fds, err := p.rpc.exchange(packet, []int{interruptFD})
	closeFDs(fds)
	if err != nil {
		return 0, err
	}
	if len(reply) != 4 || len(fds) != 0 {
		return 0, fmt.Errorf("invalid CreateThread reply")
	}
	return int32(binary.LittleEndian.Uint32(reply)), nil
}

func (t *packetTransport) FilesUpdated(update []byte, fds []int) (uint64, error) {
	p := t.currentProcess()
	if p == nil {
		return 0, errors.New("hosted peer not attached")
	}
	packet := make([]byte, 1+len(update))
	packet[0] = 3
	copy(packet[1:], update)
	reply, received, err := p.rpc.exchange(packet, fds)
	closeFDs(received)
	if err != nil {
		return 0, err
	}
	if len(reply) != 8 || len(received) != 0 {
		return 0, fmt.Errorf("invalid FilesUpdated reply")
	}
	return binary.LittleEndian.Uint64(reply), nil
}

func (t *packetTransport) SetProcessName(name []byte) error {
	p := t.currentProcess()
	if p == nil {
		return errors.New("hosted peer not attached")
	}
	packet := make([]byte, 1+len(name))
	packet[0] = 4
	copy(packet[1:], name)
	reply, received, err := p.rpc.exchange(packet, nil)
	closeFDs(received)
	if err == nil && (len(reply) != 0 || len(received) != 0) {
		return fmt.Errorf("invalid SetProcessName reply")
	}
	return err
}

func (t *packetTransport) SetProcessPriority(nice int) error {
	p := t.currentProcess()
	if p == nil {
		return errors.New("hosted peer not attached")
	}
	packet := make([]byte, 5)
	packet[0] = 5
	binary.LittleEndian.PutUint32(packet[1:], uint32(int32(nice)))
	reply, received, err := p.rpc.exchange(packet, nil)
	closeFDs(received)
	if err == nil && (len(reply) != 0 || len(received) != 0) {
		return fmt.Errorf("invalid SetProcessPriority reply")
	}
	return err
}

func (t *packetTransport) Done() <-chan struct{} { return t.done }

func (t *packetTransport) Cancel() { t.doneOnce.Do(func() { close(t.done) }) }

func (t *packetTransport) Close() {
	t.Cancel()
	t.mu.Lock()
	p := t.proc
	t.mu.Unlock()
	if p != nil {
		_ = p.rpc.file.Close()
	}
}
