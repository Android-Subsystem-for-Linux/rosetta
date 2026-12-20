//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"errors"
	"fmt"
	"sync"
	"sync/atomic"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	bluetoothObjectPath dbus.ObjectPath = "/dev/asl/Bluetooth"

	btAdapterAvailable         uint16 = 1 << 0
	btAdapterPowered           uint16 = 1 << 1
	btAdapterPermissionGranted uint16 = 1 << 2
	btAdapterLeSupported       uint16 = 1 << 3

	btHciCtlUp    uint8 = 1
	btHciCtlDown  uint8 = 2
	btHciCtlReset uint8 = 3

	btMaxPacketSize = 64 << 10

	defaultRPCBudget = 25 * time.Second
	closeRPCBudget   = 2 * time.Second
	connWaitBudget   = 3 * time.Second
	minBackoff       = 100 * time.Millisecond
	maxBackoff       = 2 * time.Second
)

// defaultControllerBDAddr is "02:41:53:4C:00:01" in Linux kernel LE wire order.
var defaultControllerBDAddr = [6]byte{0x01, 0x00, 0x4C, 0x53, 0x41, 0x02}

type adapterSnapshot struct {
	bdaddr    [6]byte
	flags     uint16
	connCount uint16
}

func (a adapterSnapshot) poweredAndPermitted() bool {
	const mask = btAdapterPowered | btAdapterPermissionGranted
	return a.flags&mask == mask
}

type connEntry struct {
	bdaddr   [6]byte
	addrType uint8
	linkType uint8
}

type connectParams struct {
	proto      uint16
	bdaddr     [6]byte
	bdaddrType uint8
	psm        uint16
	cid        uint16
	channel    uint8
	secLevel   uint8
}

type listenParams struct {
	proto    uint16
	psm      uint16
	cid      uint16
	channel  uint8
	secLevel uint8
}

type openRespData struct {
	mtu          uint16
	peerBDAddr   [6]byte
	peerAddrType uint8
}

// Stack maintains one P2P D-Bus connection (dev.asl.Bluetooth1) per container
// kernel against host BluetoothTrade and receives data-plane SOCK_SEQPACKET FDs
// via SCM_RIGHTS.
type Stack struct {
	kernel     *kernel.Kernel
	socketPath string
	ensureHost EnsureHostFunc

	ctx    stdctx.Context
	cancel stdctx.CancelFunc
	wg     sync.WaitGroup

	ueventSeq atomic.Uint64

	mu            sync.Mutex
	adapter       adapterSnapshot
	conn          *dbus.Conn
	connUp        chan struct{}
	listeners     map[uint64]*btSocket
	earlyIncoming map[uint64][]pendingBTConn
}

// NewStack constructs a Bluetooth stack connected to socketPath (host BluetoothTrade).
func NewStack(k *kernel.Kernel, socketPath string, ensureHost EnsureHostFunc) (*Stack, error) {
	if socketPath == "" {
		return nil, fmt.Errorf("bluetooth: host socket path is required")
	}
	ctx, cancel := stdctx.WithCancel(stdctx.Background())
	s := &Stack{
		kernel:     k,
		socketPath: socketPath,
		ensureHost: ensureHost,
		ctx:        ctx,
		cancel:     cancel,
		adapter: adapterSnapshot{
			bdaddr: defaultControllerBDAddr,
			flags:  btAdapterAvailable | btAdapterLeSupported,
		},
		connUp:        make(chan struct{}),
		listeners:     make(map[uint64]*btSocket),
		earlyIncoming: make(map[uint64][]pendingBTConn),
	}
	s.wg.Add(1)
	go s.runSessionLoop()
	return s, nil
}

// Close terminates the P2P D-Bus session and waits for background goroutines to exit.
func (s *Stack) Close() {
	s.cancel()
	s.mu.Lock()
	conn := s.conn
	s.mu.Unlock()
	if conn != nil {
		_ = conn.Close()
	}
	s.wg.Wait()
}

func (s *Stack) supervisorCtx() context.Context {
	if s.kernel != nil {
		return s.kernel.SupervisorContext()
	}
	return context.Background()
}

func (s *Stack) controllerBDAddr() [6]byte {
	s.mu.Lock()
	addr := s.adapter.bdaddr
	s.mu.Unlock()
	if !isZeroBDAddr(addr) {
		return addr
	}
	return defaultControllerBDAddr
}

func (s *Stack) registerListener(id uint64, sock *btSocket) {
	s.mu.Lock()
	s.listeners[id] = sock
	buffered := s.earlyIncoming[id]
	delete(s.earlyIncoming, id)
	s.mu.Unlock()
	for _, item := range buffered {
		sock.enqueueIncoming(item.bdaddr, item.addrType, item.mtu, item.token)
	}
}

func (s *Stack) unregisterListener(id uint64) {
	s.mu.Lock()
	delete(s.listeners, id)
	delete(s.earlyIncoming, id)
	s.mu.Unlock()
}

func (s *Stack) runSessionLoop() {
	defer s.wg.Done()
	backoff := minBackoff
	for {
		if s.ctx.Err() != nil {
			return
		}
		healthy, err := s.runSingleSession()
		if s.ctx.Err() != nil {
			return
		}
		if healthy {
			backoff = minBackoff
		}
		log.Debugf("bluetooth: host P2P D-Bus session ended (%v); retrying in %v", err, backoff)
		select {
		case <-s.ctx.Done():
			return
		case <-time.After(backoff):
		}
		if backoff < maxBackoff {
			backoff = min(backoff*2, maxBackoff)
		}
	}
}

func (s *Stack) runSingleSession() (bool, error) {
	conn, err := hostdev.DialP2pDbus(s.ctx, s.socketPath, s.ensureHost)
	if err != nil {
		return false, err
	}
	sigCh := make(chan *dbus.Signal, 32)
	conn.Signal(sigCh)
	defer func() {
		conn.RemoveSignal(sigCh)
		_ = conn.Close()
	}()

	initCtx, initCancel := stdctx.WithTimeout(s.ctx, defaultRPCBudget)
	bdaddr, flags, connCount, err := NewBluetooth1(conn.Object(InterfaceBluetooth1, bluetoothObjectPath)).GetAdapterInfo(initCtx)
	initCancel()
	if err != nil {
		return false, err
	}
	s.applySnapshot(bdaddr, flags, connCount)

	s.mu.Lock()
	s.conn = conn
	close(s.connUp)
	s.mu.Unlock()

	defer func() {
		s.mu.Lock()
		if s.conn == conn {
			s.conn = nil
			s.connUp = make(chan struct{})
			clear(s.earlyIncoming)
		}
		listeners := make([]*btSocket, 0, len(s.listeners))
		for _, sock := range s.listeners {
			listeners = append(listeners, sock)
		}
		s.mu.Unlock()
		for _, sock := range listeners {
			sock.stateWaiters.Notify(waiter.EventHUp | waiter.ReadableEvents)
		}
	}()

	for {
		select {
		case <-s.ctx.Done():
			return true, s.ctx.Err()
		case <-conn.Context().Done():
			return true, errors.New("p2p dbus connection closed")
		case sig, ok := <-sigCh:
			if !ok {
				return true, errors.New("dbus signal channel closed")
			}
			s.handleSignal(sig)
		}
	}
}

func (s *Stack) handleSignal(sig *dbus.Signal) {
	ev, err := LookupSignal(sig)
	if err != nil {
		return
	}
	switch typed := ev.(type) {
	case *Bluetooth1AdapterChangedSignal:
		s.applySnapshot(typed.Body.Bdaddr, typed.Body.Flags, typed.Body.ConnCount)
	case *Bluetooth1IncomingSignal:
		b := typed.Body
		peer := bytesToBDAddr(b.PeerBdaddr)
		s.mu.Lock()
		sock := s.listeners[b.ListenerId]
		if sock == nil {
			s.earlyIncoming[b.ListenerId] = append(s.earlyIncoming[b.ListenerId], pendingBTConn{
				bdaddr:   peer,
				addrType: b.PeerAddrType,
				mtu:      b.Mtu,
				token:    b.Token,
			})
		}
		s.mu.Unlock()
		if sock != nil {
			sock.enqueueIncoming(peer, b.PeerAddrType, b.Mtu, b.Token)
		}
	}
}

func (s *Stack) applySnapshot(bdaddr []byte, flags, connCount uint16) {
	snap := adapterSnapshot{
		bdaddr:    bytesToBDAddr(bdaddr),
		flags:     flags,
		connCount: connCount,
	}
	s.mu.Lock()
	if isZeroBDAddr(snap.bdaddr) {
		snap.bdaddr = s.adapter.bdaddr
	}
	s.adapter = snap
	s.mu.Unlock()
}

func (s *Stack) waitConn(ctx stdctx.Context) *dbus.Conn {
	s.mu.Lock()
	if s.conn != nil {
		c := s.conn
		s.mu.Unlock()
		return c
	}
	readyCh := s.connUp
	s.mu.Unlock()

	waitCtx, cancel := stdctx.WithTimeout(ctx, connWaitBudget)
	defer cancel()
	select {
	case <-readyCh:
	case <-waitCtx.Done():
		return nil
	case <-s.ctx.Done():
		return nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.conn
}

func (s *Stack) client(ctx stdctx.Context) (*Bluetooth1, error) {
	conn := s.waitConn(ctx)
	if conn == nil {
		return nil, unix.ECONNREFUSED
	}
	return NewBluetooth1(conn.Object(InterfaceBluetooth1, bluetoothObjectPath)), nil
}

func (s *Stack) refreshAdapter() adapterSnapshot {
	ctx, cancel := stdctx.WithTimeout(s.ctx, defaultRPCBudget)
	defer cancel()
	if cli, err := s.client(ctx); err == nil {
		if bdaddr, flags, connCount, err := cli.GetAdapterInfo(ctx); err == nil {
			s.applySnapshot(bdaddr, flags, connCount)
		}
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.adapter
}

func (s *Stack) getConnList() []connEntry {
	ctx, cancel := stdctx.WithTimeout(s.ctx, defaultRPCBudget)
	defer cancel()
	cli, err := s.client(ctx)
	if err != nil {
		return nil
	}
	raw, err := cli.GetConnList(ctx)
	if err != nil {
		return nil
	}
	out := make([]connEntry, 0, len(raw))
	for _, r := range raw {
		out = append(out, connEntry{
			bdaddr:   bytesToBDAddr(r.V0),
			addrType: r.V1,
			linkType: r.V2,
		})
	}
	return out
}

func (s *Stack) hciDevCtl(ctl uint8) error {
	ctx, cancel := stdctx.WithTimeout(s.ctx, defaultRPCBudget)
	defer cancel()
	cli, err := s.client(ctx)
	if err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.ERFKILL)
	}
	if err := cli.HciDevCtl(ctx, ctl); err != nil {
		return hostdev.DbusErrToLinux(err, linuxerr.ERFKILL)
	}
	return nil
}

func (s *Stack) openMgmt(ctx stdctx.Context) (int, *syserr.Error) {
	cli, err := s.client(ctx)
	if err != nil {
		return -1, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	fd, err := cli.OpenMgmt(ctx)
	if err != nil {
		return -1, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	return hostdev.TakeUnixFD(fd), nil
}

func (s *Stack) connect(ctx stdctx.Context, p connectParams) (int, openRespData, *syserr.Error) {
	cli, err := s.client(ctx)
	if err != nil {
		return -1, openRespData{}, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	fd, mtu, peer, peerType, err := cli.Connect(
		ctx, p.proto, p.bdaddr[:], p.bdaddrType, p.psm, p.cid, p.channel, p.secLevel,
	)
	if err != nil {
		return -1, openRespData{}, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	return hostdev.TakeUnixFD(fd), openRespData{
		mtu:          mtu,
		peerBDAddr:   bytesToBDAddr(peer),
		peerAddrType: peerType,
	}, nil
}

func (s *Stack) listen(ctx stdctx.Context, p listenParams) (uint64, uint16, *syserr.Error) {
	cli, err := s.client(ctx)
	if err != nil {
		return 0, 0, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	listenerID, assignedPSM, err := cli.Listen(ctx, p.proto, p.psm, p.cid, p.channel, p.secLevel)
	if err != nil {
		return 0, 0, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	return listenerID, assignedPSM, nil
}

func (s *Stack) closeListener(listenerID uint64) {
	ctx, cancel := stdctx.WithTimeout(s.ctx, closeRPCBudget)
	defer cancel()
	if cli, err := s.client(ctx); err == nil {
		_ = cli.CloseListener(ctx, listenerID)
	}
}

func (s *Stack) accept(ctx stdctx.Context, token uint64) (int, openRespData, *syserr.Error) {
	cli, err := s.client(ctx)
	if err != nil {
		return -1, openRespData{}, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionAborted)
	}
	fd, mtu, peer, peerType, err := cli.Accept(ctx, token)
	if err != nil {
		return -1, openRespData{}, hostdev.DbusErrToSyserr(err, syserr.ErrConnectionAborted)
	}
	return hostdev.TakeUnixFD(fd), openRespData{
		mtu:          mtu,
		peerBDAddr:   bytesToBDAddr(peer),
		peerAddrType: peerType,
	}, nil
}

func bytesToBDAddr(b []byte) [6]byte {
	var out [6]byte
	if len(b) >= 6 {
		copy(out[:], b[:6])
	}
	return out
}
