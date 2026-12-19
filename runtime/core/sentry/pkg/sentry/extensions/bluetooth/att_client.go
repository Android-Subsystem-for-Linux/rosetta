//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"errors"
	"fmt"
	"sync"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"github.com/go-ble/ble"
	"github.com/go-ble/ble/linux/gatt"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

type localNotif struct {
	handle     uint16
	value      []byte
	indication bool
}

// attClientBridge uses github.com/go-ble/ble/linux/gatt.Client to introspect a
// guest bluetoothd's local GATT server over L2CAP CID 4, sync its database to
// Android's BluetoothGattServer, and proxy incoming remote central requests.
type attClientBridge struct {
	stack  *Stack
	ctx    stdctx.Context
	cancel stdctx.CancelFunc

	mu     sync.Mutex
	closed bool
	conn   *pduConn
	gatt   *gatt.Client
	notCh  chan localNotif
}

func newATTClientBridge(stack *Stack) *attClientBridge {
	ctx, cancel := stdctx.WithCancel(stack.ctx)
	return &attClientBridge{
		stack:  stack,
		ctx:    ctx,
		cancel: cancel,
		notCh:  make(chan localNotif, 32),
	}
}

func (c *attClientBridge) attachConn(sendFn func([]byte)) error {
	addr := formatBDAddr(c.stack.controllerBDAddr())
	conn := newPDUConn(ble.MaxMTU, ble.DefaultMTU, addr, addr, sendFn)
	gc, err := gatt.NewClient(conn)
	if err != nil {
		_ = conn.Close()
		return err
	}
	gc.SetRawNotificationHandler(func(handle uint16, value []byte, indication bool) {
		select {
		case c.notCh <- localNotif{handle: handle, value: value, indication: indication}:
		default:
		}
	})
	c.mu.Lock()
	c.conn = conn
	c.gatt = gc
	c.mu.Unlock()
	return nil
}

func (c *attClientBridge) close() {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return
	}
	c.closed = true
	conn := c.conn
	c.mu.Unlock()

	if conn != nil {
		_ = conn.Close()
	}
	c.cancel()
}

// start dials the guest's local L2CAP CID 4 listener, runs GATT discovery,
// registers the database on Android, and starts the GattServerEvents bridge.
func (c *attClientBridge) start(listener *l2capSocket) error {
	peerAddr := linux.SockAddrL2{
		Family:     linux.AF_BLUETOOTH,
		CID:        l2capCIDATT,
		BDAddr:     c.stack.controllerBDAddr(),
		BDAddrType: linux.BDADDR_LE_PUBLIC,
	}
	sendFn, closeLocal, err := listener.injectLocalClient(peerAddr, c.onLocalPDU)
	if err != nil {
		return err
	}
	if err := c.attachConn(sendFn); err != nil {
		closeLocal()
		return err
	}

	db, err := c.discoverDatabase()
	if err != nil {
		closeLocal()
		return err
	}

	rpcCtx, rpcCancel := c.stack.rpcContext()
	defer rpcCancel()
	if _, err := c.stack.client.SyncGattServer(rpcCtx, &bluetoothpb.SyncGattServerRequest{
		SessionId: c.stack.sessionID,
		Database:  db,
	}); err != nil {
		closeLocal()
		return err
	}

	stream, err := c.stack.client.GattServerEvents(c.ctx)
	if err != nil {
		closeLocal()
		return err
	}
	if err := stream.Send(&bluetoothpb.GattServerResponse{
		Kind: &bluetoothpb.GattServerResponse_Register{
			Register: &bluetoothpb.SessionRef{SessionId: c.stack.sessionID},
		},
	}); err != nil {
		closeLocal()
		return err
	}

	go c.runEventBridge(stream, closeLocal)
	return nil
}

func (c *attClientBridge) onLocalPDU(pdu []byte) {
	c.mu.Lock()
	conn := c.conn
	c.mu.Unlock()
	if conn != nil {
		conn.feed(pdu)
	}
}

func (c *attClientBridge) discoverDatabase() (*bluetoothpb.GattDatabase, error) {
	c.mu.Lock()
	gc := c.gatt
	c.mu.Unlock()
	if gc == nil {
		return nil, fmt.Errorf("bluetooth: local GATT client not attached")
	}
	_, _ = gc.ExchangeMTU(ble.MaxMTU)
	prof, err := gc.DiscoverProfile(true)
	if err != nil {
		return nil, fmt.Errorf("bluetooth: discover local GATT database: %w", err)
	}
	return profileToProto(prof), nil
}

func profileToProto(prof *ble.Profile) *bluetoothpb.GattDatabase {
	db := &bluetoothpb.GattDatabase{}
	if prof == nil {
		return db
	}
	for _, svc := range prof.Services {
		svcUUID, ok := uuidFromATTBytes(svc.UUID)
		if !ok {
			continue
		}
		pbSvc := &bluetoothpb.GattServiceInfo{
			StartHandle: uint32(svc.Handle),
			EndHandle:   uint32(svc.EndHandle),
			Uuid:        svcUUID,
			Primary:     true,
		}
		for _, ch := range svc.Characteristics {
			chUUID, ok := uuidFromATTBytes(ch.UUID)
			if !ok {
				continue
			}
			pbCh := &bluetoothpb.GattCharacteristicInfo{
				DeclarationHandle: uint32(ch.Handle),
				ValueHandle:       uint32(ch.ValueHandle),
				Uuid:              chUUID,
				Properties:        uint32(ch.Property),
			}
			for _, desc := range ch.Descriptors {
				descUUID, ok := uuidFromATTBytes(desc.UUID)
				if !ok {
					continue
				}
				pbCh.Descriptors = append(pbCh.Descriptors, &bluetoothpb.GattDescriptorInfo{
					Handle: uint32(desc.Handle),
					Uuid:   descUUID,
				})
			}
			pbSvc.Characteristics = append(pbSvc.Characteristics, pbCh)
		}
		db.Services = append(db.Services, pbSvc)
	}
	return db
}

func (c *attClientBridge) runEventBridge(stream bluetoothpb.BluetoothHost_GattServerEventsClient, closeLocal func()) {
	defer closeLocal()
	var sendMu sync.Mutex
	var lastPeer string

	go func() {
		for {
			select {
			case <-c.ctx.Done():
				return
			case n := <-c.notCh:
				sendMu.Lock()
				peer := lastPeer
				_ = stream.Send(&bluetoothpb.GattServerResponse{
					Kind: &bluetoothpb.GattServerResponse_Notify{
						Notify: &bluetoothpb.GattServerNotify{
							RemoteAddress: peer,
							ValueHandle:   uint32(n.handle),
							Value:         n.value,
							Indication:    n.indication,
						},
					},
				})
				sendMu.Unlock()
			}
		}
	}()

	for {
		req, err := stream.Recv()
		if err != nil {
			return
		}
		if req.GetRemoteAddress() != "" {
			sendMu.Lock()
			lastPeer = req.GetRemoteAddress()
			sendMu.Unlock()
		}
		reply := c.proxyServerRequest(req)
		if reply != nil {
			sendMu.Lock()
			sendErr := stream.Send(&bluetoothpb.GattServerResponse{
				Kind: &bluetoothpb.GattServerResponse_Reply{Reply: reply},
			})
			sendMu.Unlock()
			if sendErr != nil {
				return
			}
		}
	}
}

func (c *attClientBridge) proxyServerRequest(req *bluetoothpb.GattServerRequest) *bluetoothpb.GattServerReply {
	c.mu.Lock()
	gc := c.gatt
	c.mu.Unlock()
	if gc == nil {
		return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: uint32(ble.ErrUnlikely)}
	}
	ac := gc.ATT()
	hdl := uint16(req.GetHandle())
	off := uint16(req.GetOffset())

	switch op := req.Op.(type) {
	case *bluetoothpb.GattServerRequest_IsRead:
		var val []byte
		var err error
		if off == 0 {
			val, err = ac.Read(hdl)
		} else {
			val, err = ac.ReadBlob(hdl, off)
		}
		return &bluetoothpb.GattServerReply{
			RequestId: req.GetRequestId(),
			AttStatus: attStatusFromErr(err),
			Value:     val,
		}

	case *bluetoothpb.GattServerRequest_Write:
		w := op.Write
		if !w.GetResponseNeeded() {
			_ = ac.WriteCommand(hdl, w.GetValue())
			return nil
		}
		var err error
		if w.GetPreparedWrite() {
			_, _, _, err = ac.PrepareWrite(hdl, off, w.GetValue())
		} else {
			err = ac.Write(hdl, w.GetValue())
		}
		return &bluetoothpb.GattServerReply{
			RequestId: req.GetRequestId(),
			AttStatus: attStatusFromErr(err),
		}

	case *bluetoothpb.GattServerRequest_ExecuteWrite:
		flag := uint8(0)
		if op.ExecuteWrite {
			flag = 1
		}
		err := ac.ExecuteWrite(flag)
		return &bluetoothpb.GattServerReply{
			RequestId: req.GetRequestId(),
			AttStatus: attStatusFromErr(err),
		}
	}
	return nil
}

func attStatusFromErr(err error) uint32 {
	if err == nil {
		return uint32(ble.ErrSuccess)
	}
	var ae ble.ATTError
	if errors.As(err, &ae) {
		return uint32(ae)
	}
	return uint32(ble.ErrUnlikely)
}
