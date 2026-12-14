package main

import (
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"os"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/goasync"
	hostedhost "github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/hosted/host"
	"golang.org/x/sys/unix"
)

type spawnedPeer struct {
	id        string
	transport *packetTransport
}

func (p *spawnedPeer) ID() string        { return p.id }
func (p *spawnedPeer) TakeBinder() int64 { return 0 }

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

	mu        sync.Mutex
	proc      *process
	latest    *hostedhost.Snapshot
	snapWake  chan struct{}
	doneOnce  sync.Once
	done      chan struct{}
	watchDone chan struct{}
}

func newPacketTransport(ctx context.Context, peer string) *packetTransport {
	return &packetTransport{
		ctx:      ctx,
		peer:     peer,
		snapWake: make(chan struct{}, 1),
		done:     make(chan struct{}),
	}
}

func (t *packetTransport) currentProcess() *process {
	t.mu.Lock()
	defer t.mu.Unlock()
	return t.proc
}

func (t *packetTransport) Attach(config []byte, memoryFD, killFD int) ([]byte, error) {
	var inherited []*os.File
	defer func() {
		for _, file := range inherited {
			_ = file.Close()
		}
	}()
	for _, borrowed := range []int{memoryFD, killFD} {
		fd, err := unix.FcntlInt(uintptr(borrowed), unix.F_DUPFD_CLOEXEC, 0)
		if err != nil {
			return nil, err
		}
		inherited = append(inherited, os.NewFile(uintptr(fd), "hosted-inherited"))
	}
	p, err := spawn(t.ctx, t.peer, inherited)
	if err != nil {
		return nil, err
	}
	watchDone := make(chan struct{})
	t.mu.Lock()
	t.proc = p
	t.watchDone = watchDone
	t.mu.Unlock()
	go t.watchPressure(p, watchDone)

	ready, fds, err := p.rpc.exchange(config, nil)
	closeFDs(fds)
	if err != nil || len(fds) != 0 {
		if err == nil {
			err = fmt.Errorf("unexpected Ready FD")
		}
		return nil, err
	}
	return ready, nil
}

func (t *packetTransport) watchPressure(p *process, done chan struct{}) {
	defer close(done)
	defer t.Cancel()
	var frame [12]byte
	for {
		n, err := p.pressure.Read(frame[:])
		if err != nil || n != len(frame) {
			return
		}
		snap := &hostedhost.Snapshot{
			SoftLimit: binary.LittleEndian.Uint32(frame[0:4]),
			OpenCount: binary.LittleEndian.Uint32(frame[4:8]),
			Reserve:   binary.LittleEndian.Uint32(frame[8:12]),
		}
		t.mu.Lock()
		t.latest = snap
		t.mu.Unlock()
		select {
		case t.snapWake <- struct{}{}:
		default:
		}
	}
}

func (t *packetTransport) CreateThread(sysmsgID uint32, interruptFD int) (int32, error) {
	p := t.currentProcess()
	if p == nil {
		return 0, errors.New("hosted peer not attached")
	}
	packet := make([]byte, 5)
	packet[0] = 1
	binary.LittleEndian.PutUint32(packet[1:], sysmsgID)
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

func (t *packetTransport) StartThread(sysmsgID uint32) error {
	p := t.currentProcess()
	if p == nil {
		return errors.New("hosted peer not attached")
	}
	packet := make([]byte, 5)
	packet[0] = 2
	binary.LittleEndian.PutUint32(packet[1:], sysmsgID)
	reply, fds, err := p.rpc.exchange(packet, nil)
	closeFDs(fds)
	if err == nil && (len(reply) != 0 || len(fds) != 0) {
		return fmt.Errorf("invalid StartThread reply")
	}
	return err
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

func (t *packetTransport) SnapshotChanged() <-chan struct{} { return t.snapWake }

func (t *packetTransport) TakeSnapshot() *hostedhost.Snapshot {
	t.mu.Lock()
	defer t.mu.Unlock()
	snap := t.latest
	t.latest = nil
	return snap
}

func (t *packetTransport) Done() <-chan struct{} { return t.done }

func (t *packetTransport) Cancel() { t.doneOnce.Do(func() { close(t.done) }) }

func (t *packetTransport) Close() {
	t.Cancel()
	t.mu.Lock()
	p := t.proc
	watchDone := t.watchDone
	t.mu.Unlock()
	if p != nil {
		_ = p.rpc.file.Close()
		_ = p.pressure.Close()
	}
	if watchDone != nil {
		<-watchDone
	}
}
