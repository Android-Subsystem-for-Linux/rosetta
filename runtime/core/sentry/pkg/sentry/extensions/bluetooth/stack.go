//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"errors"
	"fmt"
	"os"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"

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
	dbusObjectPath = dbus.ObjectPath("/dev/asl/Bluetooth")
	dbusInterface  = "dev.asl.Bluetooth1"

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

type dbusConnEntry struct {
	BDAddr   []byte
	AddrType uint8
	LinkType uint8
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

func (s *Stack) dialDBus(ctx stdctx.Context) (*dbus.Conn, error) {
	addr := "unix:path=" + s.socketPath
	conn, err := dbus.Dial(addr, dbus.WithContext(s.ctx))
	if err != nil {
		if s.ensureHost == nil || !isHostGoneErr(err) {
			return nil, err
		}
		if healErr := s.ensureHost(ctx); healErr != nil {
			return nil, healErr
		}
		conn, err = dbus.Dial(addr, dbus.WithContext(s.ctx))
		if err != nil {
			return nil, err
		}
	}
	if err := conn.Auth([]dbus.Auth{dbus.AuthExternal(strconv.Itoa(os.Getuid()))}); err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("dbus auth: %w", err)
	}
	if !conn.SupportsUnixFDs() {
		_ = conn.Close()
		return nil, errors.New("dbus peer does not support Unix FD passing")
	}
	return conn, nil
}

func isHostGoneErr(err error) bool {
	return errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ECONNREFUSED) || errors.Is(err, os.ErrNotExist)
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
	conn, err := s.dialDBus(s.ctx)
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
	call := conn.Object(dbusInterface, dbusObjectPath).CallWithContext(
		initCtx, dbusInterface+".GetAdapterInfo", 0,
	)
	initCancel()
	if call.Err != nil {
		return false, call.Err
	}
	var bdaddr []byte
	var flags, connCount uint16
	if err := call.Store(&bdaddr, &flags, &connCount); err != nil {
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
	switch sig.Name {
	case dbusInterface + ".AdapterChanged":
		if len(sig.Body) < 3 {
			return
		}
		bdaddr, ok1 := sig.Body[0].([]byte)
		flags, ok2 := sig.Body[1].(uint16)
		connCount, ok3 := sig.Body[2].(uint16)
		if ok1 && ok2 && ok3 {
			s.applySnapshot(bdaddr, flags, connCount)
		}
	case dbusInterface + ".Incoming":
		if len(sig.Body) < 5 {
			return
		}
		listenerID, ok1 := sig.Body[0].(uint64)
		token, ok2 := sig.Body[1].(uint64)
		peerBytes, ok3 := sig.Body[2].([]byte)
		peerType, ok4 := sig.Body[3].(uint8)
		mtu, ok5 := sig.Body[4].(uint16)
		if !ok1 || !ok2 || !ok3 || !ok4 || !ok5 {
			return
		}
		peer := bytesToBDAddr(peerBytes)
		s.mu.Lock()
		sock := s.listeners[listenerID]
		if sock == nil {
			s.earlyIncoming[listenerID] = append(s.earlyIncoming[listenerID], pendingBTConn{
				bdaddr:   peer,
				addrType: peerType,
				mtu:      mtu,
				token:    token,
			})
		}
		s.mu.Unlock()
		if sock != nil {
			sock.enqueueIncoming(peer, peerType, mtu, token)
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

func (s *Stack) callMethod(ctx stdctx.Context, method string, args ...any) (*dbus.Call, error) {
	conn := s.waitConn(ctx)
	if conn == nil {
		return nil, unix.ECONNREFUSED
	}
	call := conn.Object(dbusInterface, dbusObjectPath).CallWithContext(
		ctx, dbusInterface+"."+method, 0, args...,
	)
	if call.Err != nil {
		return nil, call.Err
	}
	return call, nil
}

func (s *Stack) refreshAdapter() adapterSnapshot {
	ctx, cancel := stdctx.WithTimeout(s.ctx, defaultRPCBudget)
	defer cancel()
	if call, err := s.callMethod(ctx, "GetAdapterInfo"); err == nil {
		var bdaddr []byte
		var flags, connCount uint16
		if call.Store(&bdaddr, &flags, &connCount) == nil {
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
	call, err := s.callMethod(ctx, "GetConnList")
	if err != nil {
		return nil
	}
	var raw []dbusConnEntry
	if err := call.Store(&raw); err != nil {
		return nil
	}
	out := make([]connEntry, 0, len(raw))
	for _, r := range raw {
		out = append(out, connEntry{
			bdaddr:   bytesToBDAddr(r.BDAddr),
			addrType: r.AddrType,
			linkType: r.LinkType,
		})
	}
	return out
}

func (s *Stack) hciDevCtl(ctl uint8) error {
	ctx, cancel := stdctx.WithTimeout(s.ctx, defaultRPCBudget)
	defer cancel()
	_, err := s.callMethod(ctx, "HciDevCtl", ctl)
	if err == nil {
		return nil
	}
	if errno, ok := parseDBusErrno(err); ok {
		return linuxerr.ErrorFromUnix(errno)
	}
	return linuxerr.ERFKILL
}

func (s *Stack) openMgmt(ctx stdctx.Context) (int, *syserr.Error) {
	call, err := s.callMethod(ctx, "OpenMgmt")
	if err != nil {
		return -1, dbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	var fd dbus.UnixFD
	if err := call.Store(&fd); err != nil {
		return -1, syserr.ErrIO
	}
	unix.CloseOnExec(int(fd))
	return int(fd), nil
}

func (s *Stack) connect(ctx stdctx.Context, p connectParams) (int, openRespData, *syserr.Error) {
	call, err := s.callMethod(
		ctx, "Connect",
		p.proto, p.bdaddr[:], p.bdaddrType, p.psm, p.cid, p.channel, p.secLevel,
	)
	if err != nil {
		return -1, openRespData{}, dbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	return unpackFDResp(call)
}

func (s *Stack) listen(ctx stdctx.Context, p listenParams) (uint64, uint16, *syserr.Error) {
	call, err := s.callMethod(ctx, "Listen", p.proto, p.psm, p.cid, p.channel, p.secLevel)
	if err != nil {
		return 0, 0, dbusErrToSyserr(err, syserr.ErrConnectionRefused)
	}
	var listenerID uint64
	var assignedPSM uint16
	if err := call.Store(&listenerID, &assignedPSM); err != nil {
		return 0, 0, syserr.ErrIO
	}
	return listenerID, assignedPSM, nil
}

func (s *Stack) closeListener(listenerID uint64) {
	ctx, cancel := stdctx.WithTimeout(s.ctx, closeRPCBudget)
	defer cancel()
	_, _ = s.callMethod(ctx, "CloseListener", listenerID)
}

func (s *Stack) accept(ctx stdctx.Context, token uint64) (int, openRespData, *syserr.Error) {
	call, err := s.callMethod(ctx, "Accept", token)
	if err != nil {
		return -1, openRespData{}, dbusErrToSyserr(err, syserr.ErrConnectionAborted)
	}
	return unpackFDResp(call)
}

func unpackFDResp(call *dbus.Call) (int, openRespData, *syserr.Error) {
	var fd dbus.UnixFD
	var mtu uint16
	var peer []byte
	var peerType uint8
	if err := call.Store(&fd, &mtu, &peer, &peerType); err != nil {
		return -1, openRespData{}, syserr.ErrIO
	}
	unix.CloseOnExec(int(fd))
	return int(fd), openRespData{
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

func parseDBusErrno(err error) (unix.Errno, bool) {
	var derr dbus.Error
	if errors.As(err, &derr) && len(derr.Body) > 0 {
		if msg, ok := derr.Body[0].(string); ok && strings.HasPrefix(msg, "errno:") {
			if n, convErr := strconv.Atoi(strings.TrimPrefix(msg, "errno:")); convErr == nil && n > 0 {
				return unix.Errno(n), true
			}
		}
	}
	var errno unix.Errno
	if errors.As(err, &errno) {
		return errno, true
	}
	return 0, false
}

func dbusErrToSyserr(err error, fallback *syserr.Error) *syserr.Error {
	if errno, ok := parseDBusErrno(err); ok {
		return syserr.FromError(linuxerr.ErrorFromUnix(errno))
	}
	if errors.Is(err, stdctx.DeadlineExceeded) {
		return syserr.ErrTimedOut
	}
	if errors.Is(err, stdctx.Canceled) {
		return syserr.ErrInterrupted
	}
	return fallback
}
