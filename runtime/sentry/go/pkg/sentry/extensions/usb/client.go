//go:build linux || android

package usb

import (
	"bytes"
	stdctx "context"
	"errors"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/log"
)

// wireUsbIface matches contracts/dbus/src/usb.rs UsbInterfaceWire for dbus.Store.
type wireUsbIface struct {
	ConfigValue   uint8
	IfaceNumber   uint8
	AltSetting    uint8
	IfaceClass    uint8
	IfaceSubclass uint8
	IfaceProtocol uint8
	NumEndpoints  uint8
	IfaceName     string
}

// wireUsbDevice matches contracts/dbus/src/usb.rs UsbDeviceWire for dbus.Store.
type wireUsbDevice struct {
	DeviceID          uint32
	BusNum            uint8
	DevNum            uint8
	PortNum           uint8
	VendorID          uint16
	ProductID         uint16
	BcdDevice         uint16
	BcdUSB            uint16
	DeviceClass       uint8
	DeviceSubclass    uint8
	DeviceProtocol    uint8
	MaxPacketSize0    uint8
	NumConfigurations uint8
	ActiveConfig      uint8
	SpeedCode         uint8
	HasPermission     bool
	Manufacturer      string
	Product           string
	Serial            string
	RawDescriptors    []byte
	Interfaces        []wireUsbIface
}

func recordFromWire(w wireUsbDevice) *usbDeviceRecord {
	ifaces := make([]usbIfaceRecord, 0, len(w.Interfaces))
	for _, iw := range w.Interfaces {
		ifaces = append(ifaces, usbIfaceRecord{
			configValue:   iw.ConfigValue,
			ifaceNumber:   iw.IfaceNumber,
			altSetting:    iw.AltSetting,
			ifaceClass:    iw.IfaceClass,
			ifaceSubclass: iw.IfaceSubclass,
			ifaceProtocol: iw.IfaceProtocol,
			numEndpoints:  iw.NumEndpoints,
			ifaceName:     iw.IfaceName,
		})
	}
	return &usbDeviceRecord{
		deviceID:          w.DeviceID,
		busNum:            w.BusNum,
		devNum:            w.DevNum,
		portNum:           w.PortNum,
		vendorID:          w.VendorID,
		productID:         w.ProductID,
		bcdDevice:         w.BcdDevice,
		bcdUSB:            w.BcdUSB,
		deviceClass:       w.DeviceClass,
		deviceSubclass:    w.DeviceSubclass,
		deviceProtocol:    w.DeviceProtocol,
		maxPacketSize0:    w.MaxPacketSize0,
		numConfigurations: w.NumConfigurations,
		activeConfig:      w.ActiveConfig,
		speedCode:         w.SpeedCode,
		hasPermission:     w.HasPermission,
		manufacturer:      w.Manufacturer,
		product:           w.Product,
		serial:            w.Serial,
		rawDescriptors:    bytes.Clone(w.RawDescriptors),
		interfaces:        ifaces,
	}
}

func wireFromGenerated(g struct {
	V0  uint32
	V1  uint8
	V2  uint8
	V3  uint8
	V4  uint16
	V5  uint16
	V6  uint16
	V7  uint16
	V8  uint8
	V9  uint8
	V10 uint8
	V11 uint8
	V12 uint8
	V13 uint8
	V14 uint8
	V15 bool
	V16 string
	V17 string
	V18 string
	V19 []byte
	V20 []struct {
		V0 uint8
		V1 uint8
		V2 uint8
		V3 uint8
		V4 uint8
		V5 uint8
		V6 uint8
		V7 string
	}
}) wireUsbDevice {
	ifaces := make([]wireUsbIface, 0, len(g.V20))
	for _, ig := range g.V20 {
		ifaces = append(ifaces, wireUsbIface{
			ConfigValue:   ig.V0,
			IfaceNumber:   ig.V1,
			AltSetting:    ig.V2,
			IfaceClass:    ig.V3,
			IfaceSubclass: ig.V4,
			IfaceProtocol: ig.V5,
			NumEndpoints:  ig.V6,
			IfaceName:     ig.V7,
		})
	}
	return wireUsbDevice{
		DeviceID:          g.V0,
		BusNum:            g.V1,
		DevNum:            g.V2,
		PortNum:           g.V3,
		VendorID:          g.V4,
		ProductID:         g.V5,
		BcdDevice:         g.V6,
		BcdUSB:            g.V7,
		DeviceClass:       g.V8,
		DeviceSubclass:    g.V9,
		DeviceProtocol:    g.V10,
		MaxPacketSize0:    g.V11,
		NumConfigurations: g.V12,
		ActiveConfig:      g.V13,
		SpeedCode:         g.V14,
		HasPermission:     g.V15,
		Manufacturer:      g.V16,
		Product:           g.V17,
		Serial:            g.V18,
		RawDescriptors:    g.V19,
		Interfaces:        ifaces,
	}
}

func (h *Hub) probeInitialDevices(ctx stdctx.Context) error {
	conn, err := hostdev.DialP2pDbus(ctx, h.socketPath, h.ensureHost)
	if err != nil {
		return err
	}
	defer func() { _ = conn.Close() }()
	proxy := NewUsb1(conn.Object(InterfaceUsb1, usbObjectPath))
	raw, err := proxy.ListDevices(ctx)
	if err != nil {
		return err
	}
	recs := make([]*usbDeviceRecord, 0, len(raw))
	for _, g := range raw {
		recs = append(recs, recordFromWire(wireFromGenerated(g)))
	}
	h.reconcileDevices(recs, false /* emitUevent */)
	return nil
}

func (h *Hub) runLoop() {
	defer h.wg.Done()
	backoff := usbMinBackoff
	for {
		if h.ctx.Err() != nil {
			return
		}
		healthy, err := h.runSingleSession()
		if h.ctx.Err() != nil {
			return
		}
		if healthy {
			backoff = usbMinBackoff
		}
		log.Debugf("usb: P2P D-Bus session ended (%v); retrying in %v", err, backoff)
		select {
		case <-h.ctx.Done():
			return
		case <-h.reconnectNow:
		case <-time.After(backoff):
		}
		if backoff < usbMaxBackoff {
			backoff = min(backoff*2, usbMaxBackoff)
		}
	}
}

func (h *Hub) runSingleSession() (bool, error) {
	conn, err := hostdev.DialP2pDbus(h.ctx, h.socketPath, h.ensureHost)
	if err != nil {
		return false, err
	}
	proxy := NewUsb1(conn.Object(InterfaceUsb1, usbObjectPath))

	// Register signal channel BEFORE ListDevices so orderedFDSignalHandler buffers
	// any hotplug event arriving concurrently with initial reconciliation.
	sigCh := make(chan *dbus.Signal, 64)
	conn.Signal(sigCh)

	h.connMu.Lock()
	oldConn := h.conn
	h.conn = conn
	h.proxy = proxy
	select {
	case <-h.connReady:
	default:
		close(h.connReady)
	}
	h.connMu.Unlock()
	if oldConn != nil && oldConn != conn {
		_ = oldConn.Close()
	}
	defer func() {
		conn.RemoveSignal(sigCh)
		h.connMu.Lock()
		if h.conn == conn {
			h.conn = nil
			h.proxy = nil
			h.connReady = make(chan struct{})
		}
		h.connMu.Unlock()
		_ = conn.Close()
	}()

	listCtx, cancel := stdctx.WithTimeout(h.ctx, usbInitialProbeLimit)
	raw, err := proxy.ListDevices(listCtx)
	cancel()
	if err != nil {
		return false, err
	}
	recs := make([]*usbDeviceRecord, 0, len(raw))
	for _, g := range raw {
		recs = append(recs, recordFromWire(wireFromGenerated(g)))
	}
	h.reconcileDevices(recs, true /* emitUevent */)

	for {
		select {
		case <-h.ctx.Done():
			return true, h.ctx.Err()
		case <-conn.Context().Done():
			return true, errors.New("p2p dbus connection closed")
		case sig, ok := <-sigCh:
			if !ok {
				return true, errors.New("signal channel closed")
			}
			h.handleSignal(sig)
		}
	}
}

func (h *Hub) handleSignal(sig *dbus.Signal) {
	if sig == nil {
		return
	}
	switch sig.Name {
	case InterfaceUsb1 + ".DeviceAdded":
		var w wireUsbDevice
		if err := dbus.Store(sig.Body, &w); err == nil {
			h.applyDeviceUpsert(recordFromWire(w), true)
		}
	case InterfaceUsb1 + ".DeviceUpdated":
		var w wireUsbDevice
		if err := dbus.Store(sig.Body, &w); err == nil {
			h.applyDeviceUpsert(recordFromWire(w), true)
		}
	case InterfaceUsb1 + ".DeviceRemoved":
		var deviceID uint32
		if err := dbus.Store(sig.Body, &deviceID); err == nil {
			h.applyDeviceRemove(deviceID, true)
		}
	default:
		hostdev.CloseSignalFDs(sig)
	}
}

func (h *Hub) openHostDevice(dialCtx, rpcCtx stdctx.Context, deviceID uint32, requestPermission bool) (uint64, *usbDeviceRecord, int, error) {
	proxy, err := h.acquireProxy(dialCtx)
	if err != nil {
		return 0, nil, -1, hostdev.DbusErrToLinux(err, linuxerr.ENODEV)
	}
	leaseID, rawDev, unixFD, err := proxy.OpenDevice(rpcCtx, deviceID, requestPermission)
	if err != nil {
		return 0, nil, -1, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	rawFD := hostdev.TakeUnixFD(unixFD)
	if rawFD < 0 {
		h.closeHostLease(leaseID)
		return 0, nil, -1, linuxerr.EIO
	}
	rec := recordFromWire(wireFromGenerated(rawDev))
	h.updateOpenedDevice(rec)
	return leaseID, rec, rawFD, nil
}

func (h *Hub) closeHostLease(leaseID uint64) {
	if leaseID == 0 || h.closed.Load() {
		return
	}
	h.connMu.Lock()
	proxy := h.proxy
	h.connMu.Unlock()
	if proxy == nil {
		return
	}
	ctx, cancel := stdctx.WithTimeout(stdctx.Background(), usbCloseLeaseTimeout)
	defer cancel()
	_ = proxy.CloseDevice(ctx, leaseID)
}

// acquireProxy returns the Hub's persistent P2P D-Bus proxy. Because UsbServer
// binds connection-scoped leases to the opening P2P D-Bus connection, this never
// returns a short-lived connection whose close would drop leases.
func (h *Hub) acquireProxy(dialCtx stdctx.Context) (*Usb1, error) {
	if h.socketPath == "" {
		return nil, unix.ENODEV
	}
	for {
		h.connMu.Lock()
		if h.conn != nil && h.conn.Context().Err() == nil && h.proxy != nil {
			p := h.proxy
			h.connMu.Unlock()
			return p, nil
		}
		if !h.started.Load() {
			h.connMu.Unlock()
			return h.dialStandaloneProxy(dialCtx)
		}
		readyCh := h.connReady
		h.connMu.Unlock()

		select {
		case h.reconnectNow <- struct{}{}:
		default:
		}
		select {
		case <-readyCh:
		case <-dialCtx.Done():
			return nil, dialCtx.Err()
		case <-h.ctx.Done():
			return nil, unix.ENODEV
		}
	}
}

func (h *Hub) dialStandaloneProxy(dialCtx stdctx.Context) (*Usb1, error) {
	// Bind the long-lived connection lifetime to h.ctx (not dialCtx) so cancelling
	// dialCtx after acquireProxy returns does not tear down the P2P D-Bus link.
	conn, err := hostdev.DialP2pDbusWithConnCtx(dialCtx, h.ctx, h.socketPath, h.ensureHost)
	if err != nil {
		return nil, err
	}
	proxy := NewUsb1(conn.Object(InterfaceUsb1, usbObjectPath))
	h.connMu.Lock()
	if h.conn != nil && h.conn.Context().Err() == nil && h.proxy != nil {
		existing := h.proxy
		h.connMu.Unlock()
		_ = conn.Close()
		return existing, nil
	}
	if h.closed.Load() {
		h.connMu.Unlock()
		_ = conn.Close()
		return nil, unix.ENODEV
	}
	h.conn = conn
	h.proxy = proxy
	h.connMu.Unlock()
	return proxy, nil
}
