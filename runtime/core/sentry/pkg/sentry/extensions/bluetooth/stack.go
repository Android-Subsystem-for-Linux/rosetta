//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"net"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"golang.org/x/sys/unix"
	"google.golang.org/grpc"
	grpcbackoff "google.golang.org/grpc/backoff"
	"google.golang.org/grpc/credentials/insecure"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
)

// EnsureHostFunc wakes or restarts the on-demand host BluetoothTrade singleton
// when dialing its Unix socket fails with ENOENT or ECONNREFUSED.
type EnsureHostFunc func(ctx stdctx.Context) error

const (
	defaultControllerAddr = "02:41:53:4C:00:01"
	defaultControllerName = "ASL Virtual Bluetooth"
	defaultShortName      = "ASL-BT"
	defaultRPCBudget      = 25 * time.Second
)

type sdpChannelKey struct {
	addr    string
	channel uint8
}

type l2capListenKey struct {
	psm        uint16
	cid        uint16
	bdaddrType uint8
}

// Stack holds the per-kernel Bluetooth virtualization state and host gRPC client.
type Stack struct {
	kernel     *kernel.Kernel
	socketPath string
	sessionID  string

	ctx    stdctx.Context
	cancel stdctx.CancelFunc
	conn   *grpc.ClientConn
	client bluetoothpb.BluetoothHostClient
	wg     sync.WaitGroup

	ueventSeq atomic.Uint64

	mu             sync.Mutex
	adapter        *bluetoothpb.AdapterInfo
	localName      string
	localShortName string
	appearance     uint16
	devClass       [3]byte
	uuids          map[[16]byte]uint8
	advInstances   map[uint8]*bluetoothpb.AdvertisingRequest
	discovering    bool
	discoveryMask  uint32

	mgmtSockets    map[*hciSocket]struct{}
	gattSessions   map[string]*attServerBridge
	activeConns    map[string]linux.SockAddrL2
	l2capListeners map[l2capListenKey]*l2capSocket
	sdpChannels    map[sdpChannelKey]string
	sdpPeerUUIDs   map[string][]string
	gattServer     *attClientBridge
}

// NewStack constructs a Bluetooth stack connected to socketPath (host BluetoothTrade).
// ensureHost, when non-nil, wakes or restarts BluetoothTrade on ENOENT/ECONNREFUSED.
func NewStack(k *kernel.Kernel, socketPath string, ensureHost EnsureHostFunc) (*Stack, error) {
	if socketPath == "" {
		return nil, fmt.Errorf("bluetooth: host socket path is required")
	}
	var rawID [16]byte
	if _, err := rand.Read(rawID[:]); err != nil {
		return nil, fmt.Errorf("bluetooth: generate session ID: %w", err)
	}
	conn, err := grpc.NewClient(
		"passthrough:///unix://"+socketPath,
		grpc.WithTransportCredentials(insecure.NewCredentials()),
		grpc.WithConnectParams(grpc.ConnectParams{
			Backoff: grpcbackoff.Config{
				BaseDelay:  100 * time.Millisecond,
				Multiplier: 1.6,
				Jitter:     0.2,
				MaxDelay:   2 * time.Second,
			},
			MinConnectTimeout: 5 * time.Second,
		}),
		grpc.WithContextDialer(func(ctx stdctx.Context, _ string) (net.Conn, error) {
			return dialWithSelfHeal(ctx, socketPath, ensureHost)
		}),
	)
	if err != nil {
		return nil, fmt.Errorf("bluetooth: dial %s: %w", socketPath, err)
	}

	ctx, cancel := stdctx.WithCancel(stdctx.Background())
	s := &Stack{
		kernel:     k,
		socketPath: socketPath,
		sessionID:  hex.EncodeToString(rawID[:]),
		ctx:        ctx,
		cancel:     cancel,
		conn:       conn,
		client:     bluetoothpb.NewBluetoothHostClient(conn),
		adapter: &bluetoothpb.AdapterInfo{
			Address:               defaultControllerAddr,
			Name:                  defaultControllerName,
			Available:             true,
			LeSupported:           true,
			LePeripheralSupported: true,
		},
		localName:      defaultControllerName,
		localShortName: defaultShortName,
		uuids:          make(map[[16]byte]uint8),
		advInstances:   make(map[uint8]*bluetoothpb.AdvertisingRequest),
		mgmtSockets:    make(map[*hciSocket]struct{}),
		gattSessions:   make(map[string]*attServerBridge),
		activeConns:    make(map[string]linux.SockAddrL2),
		l2capListeners: make(map[l2capListenKey]*l2capSocket),
		sdpChannels:    make(map[sdpChannelKey]string),
		sdpPeerUUIDs:   make(map[string][]string),
	}

	s.wg.Add(1)
	go s.runEventLoop()
	return s, nil
}

// Close tears down the gRPC session and all active bridges.
func (s *Stack) Close() {
	s.cancel()

	s.mu.Lock()
	srv := s.gattServer
	s.gattServer = nil
	gatts := make([]*attServerBridge, 0, len(s.gattSessions))
	for _, g := range s.gattSessions {
		gatts = append(gatts, g)
	}
	clear(s.gattSessions)
	s.mu.Unlock()

	if srv != nil {
		srv.close()
	}
	for _, g := range gatts {
		g.close()
	}
	_ = s.conn.Close()
	s.wg.Wait()
}

func (s *Stack) rpcContext() (stdctx.Context, stdctx.CancelFunc) {
	return stdctx.WithTimeout(s.ctx, defaultRPCBudget)
}

func (s *Stack) refreshAdapter() *bluetoothpb.AdapterInfo {
	ctx, cancel := s.rpcContext()
	defer cancel()
	info, err := s.client.GetAdapterInfo(ctx, &bluetoothpb.SessionRef{SessionId: s.sessionID})
	if err == nil && info != nil {
		s.applyAdapterSnapshot(info, false)
	}
	s.mu.Lock()
	defer s.mu.Unlock()
	return s.adapter
}

func dialWithSelfHeal(ctx stdctx.Context, socketPath string, ensureHost EnsureHostFunc) (net.Conn, error) {
	var d net.Dialer
	conn, err := d.DialContext(ctx, "unix", socketPath)
	if err == nil {
		return conn, nil
	}
	if ensureHost == nil || (!errors.Is(err, unix.ENOENT) && !errors.Is(err, unix.ECONNREFUSED)) {
		return nil, err
	}
	if healErr := ensureHost(ctx); healErr != nil {
		return nil, healErr
	}
	return d.DialContext(ctx, "unix", socketPath)
}

func (s *Stack) runEventLoop() {
	defer s.wg.Done()
	backoff := 100 * time.Millisecond
	for {
		if s.ctx.Err() != nil {
			return
		}
		connected, err := s.runSingleSession()
		if s.ctx.Err() != nil {
			return
		}
		if connected {
			backoff = 100 * time.Millisecond
		}
		log.Debugf("bluetooth: host session ended (%v); retrying in %v", err, backoff)
		select {
		case <-s.ctx.Done():
			return
		case <-time.After(backoff):
		}
		if backoff < 2*time.Second {
			backoff *= 2
		}
	}
}

func (s *Stack) runSingleSession() (bool, error) {
	stream, err := s.client.Session(s.ctx)
	if err != nil {
		return false, err
	}
	if err := stream.Send(&bluetoothpb.ClientSignal{
		Kind: &bluetoothpb.ClientSignal_Hello{
			Hello: &bluetoothpb.SessionHello{SessionId: s.sessionID},
		},
	}); err != nil {
		return false, err
	}
	connected := false
	for {
		ev, err := stream.Recv()
		if err != nil {
			return connected, err
		}
		connected = true
		s.handleHostEvent(ev)
	}
}

func (s *Stack) handleHostEvent(ev *bluetoothpb.HostEvent) {
	if ev == nil {
		return
	}
	switch kind := ev.Kind.(type) {
	case *bluetoothpb.HostEvent_AdapterChanged:
		s.applyAdapterSnapshot(kind.AdapterChanged, true)
	case *bluetoothpb.HostEvent_DeviceFound:
		s.broadcastDeviceFound(kind.DeviceFound)
	case *bluetoothpb.HostEvent_DiscoveryChanged:
		s.mu.Lock()
		s.discovering = kind.DiscoveryChanged.GetDiscovering()
		s.discoveryMask = kind.DiscoveryChanged.GetTransportMask()
		s.mu.Unlock()
		s.broadcastMGMTEvent(mgmtEvDiscovering, encodeDiscoveringEvent(
			uint8(kind.DiscoveryChanged.GetTransportMask()),
			kind.DiscoveryChanged.GetDiscovering(),
		))
	case *bluetoothpb.HostEvent_BondChanged:
		s.handleBondChanged(kind.BondChanged)
	case *bluetoothpb.HostEvent_GattNotification:
		s.deliverGattNotification(kind.GattNotification)
	case *bluetoothpb.HostEvent_GattDisconnected:
		s.deliverGattDisconnect(kind.GattDisconnected)
	case *bluetoothpb.HostEvent_PeripheralConnected:
		s.handlePeripheralConnected(kind.PeripheralConnected)
	case *bluetoothpb.HostEvent_PeripheralDisconnected:
		s.handlePeripheralDisconnected(kind.PeripheralDisconnected)
	}
}

func (s *Stack) applyAdapterSnapshot(info *bluetoothpb.AdapterInfo, broadcast bool) {
	if info == nil {
		return
	}
	s.mu.Lock()
	oldSettings := s.currentSettingsLocked()
	s.adapter = info
	if info.GetName() != "" && s.localName == defaultControllerName {
		s.localName = info.GetName()
	}
	if cod := info.GetClassOfDevice(); cod != 0 && s.devClass == [3]byte{} {
		s.devClass = [3]byte{byte(cod), byte(cod >> 8), byte(cod >> 16)}
	}
	newSettings := s.currentSettingsLocked()
	s.mu.Unlock()

	if broadcast && newSettings != oldSettings {
		s.broadcastMGMTEvent(mgmtEvNewSettings, encodeUint32LE(newSettings))
	}
}

func (s *Stack) handleBondChanged(ev *bluetoothpb.BondStateChanged) {
	if ev == nil || ev.Device == nil {
		return
	}
	bdaddr, ok := parseBDAddr(ev.Device.GetAddress())
	if !ok {
		return
	}
	addrType := addrTypeFromProto(ev.Device.GetAddressType())
	if !ev.GetBonded() {
		s.broadcastMGMTEvent(mgmtEvDeviceUnpaired, encodeMGMTAddr(bdaddr, addrType))
	}
}

func (s *Stack) deliverGattNotification(ev *bluetoothpb.GattNotification) {
	if ev == nil {
		return
	}
	s.mu.Lock()
	bridge := s.gattSessions[ev.GetConnId()]
	s.mu.Unlock()
	if bridge != nil {
		bridge.pushNotification(uint16(ev.GetValueHandle()), ev.GetData(), ev.GetIndication())
	}
}

func (s *Stack) deliverGattDisconnect(ev *bluetoothpb.GattDisconnected) {
	if ev == nil {
		return
	}
	s.mu.Lock()
	bridge := s.gattSessions[ev.GetConnId()]
	delete(s.gattSessions, ev.GetConnId())
	s.mu.Unlock()
	if bridge != nil {
		bridge.onHostDisconnect(uint8(ev.GetReason()))
	}
}

func (s *Stack) handlePeripheralConnected(ev *bluetoothpb.PeripheralConnected) {
	if ev == nil {
		return
	}
	bdaddr, ok := parseBDAddr(ev.GetAddress())
	if !ok {
		return
	}
	addrType := addrTypeFromProto(ev.GetAddressType())
	s.recordConnection(bdaddr, addrType, true)
}

func (s *Stack) handlePeripheralDisconnected(ev *bluetoothpb.PeripheralDisconnected) {
	if ev == nil {
		return
	}
	bdaddr, ok := parseBDAddr(ev.GetAddress())
	if !ok {
		return
	}
	addrType := addrTypeFromProto(ev.GetAddressType())
	s.recordConnection(bdaddr, addrType, false)
}

func (s *Stack) registerMGMT(sock *hciSocket) {
	s.mu.Lock()
	s.mgmtSockets[sock] = struct{}{}
	s.mu.Unlock()
}

func (s *Stack) unregisterMGMT(sock *hciSocket) {
	s.mu.Lock()
	delete(s.mgmtSockets, sock)
	s.mu.Unlock()
}

func (s *Stack) broadcastMGMTEvent(eventCode uint16, payload []byte) {
	frame := encodeMGMTEvent(eventCode, 0, payload)
	s.mu.Lock()
	targets := make([]*hciSocket, 0, len(s.mgmtSockets))
	for sock := range s.mgmtSockets {
		targets = append(targets, sock)
	}
	s.mu.Unlock()

	ctx := s.kernel.SupervisorContext()
	for _, sock := range targets {
		sock.enqueuePacket(ctx, frame)
	}
}

func (s *Stack) broadcastDeviceFound(ev *bluetoothpb.DeviceFound) {
	if ev == nil {
		return
	}
	bdaddr, ok := parseBDAddr(ev.GetAddress())
	if !ok {
		return
	}
	addrType := addrTypeFromProto(ev.GetAddressType())
	flags := ev.GetFlags()
	if !ev.GetConnectable() {
		flags |= mgmtDevFoundNotConnectable
	}
	s.broadcastMGMTEvent(mgmtEvDeviceFound, encodeDeviceFoundEvent(
		bdaddr, addrType, int8(ev.GetRssi()), flags, ev.GetEirData(),
	))
}

func (s *Stack) recordConnection(bdaddr [6]byte, addrType uint8, connected bool) {
	key := strings.ToUpper(formatBDAddr(bdaddr))
	s.mu.Lock()
	if connected {
		s.activeConns[key] = linux.SockAddrL2{
			Family:     linux.AF_BLUETOOTH,
			BDAddr:     bdaddr,
			BDAddrType: addrType,
		}
	} else {
		delete(s.activeConns, key)
	}
	s.mu.Unlock()

	if connected {
		s.broadcastMGMTEvent(mgmtEvDeviceConnected, encodeDeviceConnectedEvent(bdaddr, addrType))
	} else {
		s.broadcastMGMTEvent(mgmtEvDeviceDisconnected, encodeDeviceDisconnectedEvent(bdaddr, addrType))
	}
}

func (s *Stack) registerGattSession(connID string, bridge *attServerBridge) {
	s.mu.Lock()
	s.gattSessions[connID] = bridge
	s.mu.Unlock()
}

func (s *Stack) unregisterGattSession(connID string) {
	s.mu.Lock()
	delete(s.gattSessions, connID)
	s.mu.Unlock()
}

func (s *Stack) registerL2CAPListener(key l2capListenKey, sock *l2capSocket) {
	s.mu.Lock()
	s.l2capListeners[key] = sock
	s.mu.Unlock()
}

func (s *Stack) unregisterL2CAPListener(key l2capListenKey, sock *l2capSocket) {
	s.mu.Lock()
	if s.l2capListeners[key] == sock {
		delete(s.l2capListeners, key)
	}
	s.mu.Unlock()
}

func (s *Stack) findLocalATTListener() *l2capSocket {
	s.mu.Lock()
	defer s.mu.Unlock()
	for k, sock := range s.l2capListeners {
		if k.cid == l2capCIDATT {
			return sock
		}
	}
	return nil
}

// ensureGattServerBridge introspects the guest bluetoothd's local GATT server
// (bound on L2CAP CID 4) and synchronizes its attribute database to Android.
func (s *Stack) ensureGattServerBridge() {
	listener := s.findLocalATTListener()
	if listener == nil {
		return
	}
	s.mu.Lock()
	if s.gattServer != nil {
		s.mu.Unlock()
		return
	}
	bridge := newATTClientBridge(s)
	s.gattServer = bridge
	s.mu.Unlock()

	if err := bridge.start(listener); err != nil {
		log.Warningf("bluetooth: start local GATT server introspection failed: %v", err)
		s.mu.Lock()
		if s.gattServer == bridge {
			s.gattServer = nil
		}
		s.mu.Unlock()
		bridge.close()
	}
}

func (s *Stack) registerSDPChannels(addr string, uuids []string) []sdpChannelBinding {
	normAddr := strings.ToUpper(addr)
	s.mu.Lock()
	defer s.mu.Unlock()

	s.sdpPeerUUIDs[normAddr] = append([]string(nil), uuids...)
	bindings := make([]sdpChannelBinding, 0, len(uuids))
	ch := uint8(1)
	for _, raw := range uuids {
		u := normalizeUUID(raw)
		if u == "" || ch > 30 {
			continue
		}
		s.sdpChannels[sdpChannelKey{addr: normAddr, channel: ch}] = u
		bindings = append(bindings, sdpChannelBinding{uuid: u, channel: ch})
		ch++
	}
	return bindings
}

func (s *Stack) lookupRFCOMMUUID(addr string, channel uint8) string {
	normAddr := strings.ToUpper(addr)
	s.mu.Lock()
	u, ok := s.sdpChannels[sdpChannelKey{addr: normAddr, channel: channel}]
	s.mu.Unlock()
	if ok && u != "" {
		return u
	}

	// Lazily query host SDP UUIDs if guest connected directly without an explicit
	// SDP query first.
	ctx, cancel := s.rpcContext()
	defer cancel()
	resp, err := s.client.FetchUuids(ctx, &bluetoothpb.PeerRequest{
		SessionId: s.sessionID,
		Peer: &bluetoothpb.PeerAddress{
			Address:     normAddr,
			AddressType: bluetoothpb.AddressType_ADDRESS_TYPE_BREDR,
		},
	})
	if err == nil && resp != nil && len(resp.GetUuids()) > 0 {
		s.registerSDPChannels(normAddr, resp.GetUuids())
		s.mu.Lock()
		u = s.sdpChannels[sdpChannelKey{addr: normAddr, channel: channel}]
		s.mu.Unlock()
		if u != "" {
			return u
		}
	}
	if channel == 1 {
		return sppUUID
	}
	return ""
}

func (s *Stack) controllerBDAddr() [6]byte {
	s.mu.Lock()
	raw := ""
	if s.adapter != nil {
		raw = s.adapter.GetAddress()
	}
	s.mu.Unlock()
	if addr, ok := parseBDAddr(raw); ok && !isZeroBDAddr(addr) {
		return addr
	}
	addr, _ := parseBDAddr(defaultControllerAddr)
	return addr
}

func (s *Stack) supportedSettingsLocked() uint32 {
	settings := mgmtSettingPowered |
		mgmtSettingConnectable |
		mgmtSettingBondable |
		mgmtSettingSSP |
		mgmtSettingBREDR |
		mgmtSettingLE |
		mgmtSettingSecureConn
	if s.adapter == nil || s.adapter.GetLePeripheralSupported() {
		settings |= mgmtSettingAdvertising
	}
	return settings
}

func (s *Stack) currentSettingsLocked() uint32 {
	var settings uint32
	if s.adapter != nil && s.adapter.GetPowered() && s.adapter.GetPermissionGranted() {
		settings |= mgmtSettingPowered |
			mgmtSettingConnectable |
			mgmtSettingBondable |
			mgmtSettingSSP |
			mgmtSettingBREDR
		if s.adapter.GetLeSupported() {
			settings |= mgmtSettingLE | mgmtSettingSecureConn
		}
		if s.adapter.GetDiscoverable() {
			settings |= mgmtSettingDiscoverable
		}
		if len(s.advInstances) > 0 {
			settings |= mgmtSettingAdvertising
		}
	}
	return settings
}
