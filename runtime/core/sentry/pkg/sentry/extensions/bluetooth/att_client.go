//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"encoding/binary"
	"fmt"
	"sync"
	"time"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

// attClientBridge introspects a guest bluetoothd's local GATT server via its
// listening L2CAP CID 4 socket, syncs the attribute table to Android's
// BluetoothGattServer, and proxies incoming remote central ATT requests.
type attClientBridge struct {
	stack  *Stack
	ctx    stdctx.Context
	cancel stdctx.CancelFunc

	mu     sync.Mutex
	closed bool
	sendFn func([]byte)
	rspCh  chan []byte
	notCh  chan []byte
	txMu   sync.Mutex
}

func newATTClientBridge(stack *Stack) *attClientBridge {
	ctx, cancel := stdctx.WithCancel(stack.ctx)
	return &attClientBridge{
		stack:  stack,
		ctx:    ctx,
		cancel: cancel,
		rspCh:  make(chan []byte, 4),
		notCh:  make(chan []byte, 32),
	}
}

func (c *attClientBridge) close() {
	c.mu.Lock()
	if c.closed {
		c.mu.Unlock()
		return
	}
	c.closed = true
	c.mu.Unlock()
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
	c.sendFn = sendFn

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
	if len(pdu) == 0 {
		return
	}
	cp := append([]byte(nil), pdu...)
	if pdu[0] == attOpHandleValueNotif || pdu[0] == attOpHandleValueInd {
		if pdu[0] == attOpHandleValueInd && c.sendFn != nil {
			c.sendFn([]byte{attOpHandleValueConf})
		}
		select {
		case c.notCh <- cp:
		default:
		}
		return
	}
	select {
	case c.rspCh <- cp:
	default:
	}
}

func (c *attClientBridge) roundTrip(req []byte) ([]byte, error) {
	c.txMu.Lock()
	defer c.txMu.Unlock()

	if c.sendFn == nil {
		return nil, fmt.Errorf("bluetooth: local ATT channel closed")
	}
	// Drain any stale response before issuing the next sequential ATT request.
	for {
		select {
		case <-c.rspCh:
		default:
			goto send
		}
	}
send:
	c.sendFn(req)
	select {
	case rsp := <-c.rspCh:
		return rsp, nil
	case <-time.After(5 * time.Second):
		return nil, fmt.Errorf("bluetooth: local ATT request 0x%02x timed out", req[0])
	case <-c.ctx.Done():
		return nil, c.ctx.Err()
	}
}

func (c *attClientBridge) discoverDatabase() (*bluetoothpb.GattDatabase, error) {
	var mtuReq [3]byte
	mtuReq[0] = attOpExchangeMTUReq
	binary.LittleEndian.PutUint16(mtuReq[1:3], attMaxMTU)
	_, _ = c.roundTrip(mtuReq[:])

	services, err := c.discoverServices()
	if err != nil {
		return nil, err
	}
	for _, svc := range services {
		chars, err := c.discoverCharacteristics(uint16(svc.StartHandle), uint16(svc.EndHandle))
		if err != nil {
			return nil, err
		}
		svc.Characteristics = chars
		for idx, ch := range chars {
			endHdl := uint16(svc.EndHandle)
			if idx+1 < len(chars) {
				endHdl = uint16(chars[idx+1].DeclarationHandle) - 1
			}
			if uint16(ch.ValueHandle)+1 <= endHdl {
				descs, err := c.discoverDescriptors(uint16(ch.ValueHandle)+1, endHdl)
				if err == nil {
					ch.Descriptors = descs
				}
			}
		}
	}
	return &bluetoothpb.GattDatabase{Services: services}, nil
}

func (c *attClientBridge) discoverServices() ([]*bluetoothpb.GattServiceInfo, error) {
	var services []*bluetoothpb.GattServiceInfo
	start := uint16(0x0001)
	for start != 0 {
		var req [7]byte
		req[0] = attOpReadByGroupReq
		binary.LittleEndian.PutUint16(req[1:3], start)
		binary.LittleEndian.PutUint16(req[3:5], 0xFFFF)
		binary.LittleEndian.PutUint16(req[5:7], attPrimaryServiceUUID)

		rsp, err := c.roundTrip(req[:])
		if err != nil {
			return nil, err
		}
		if len(rsp) >= 5 && rsp[0] == attOpErrorRsp {
			if rsp[4] == attErrAttrNotFound {
				break
			}
			return nil, fmt.Errorf("bluetooth: service discovery error 0x%02x", rsp[4])
		}
		if len(rsp) < 2 || rsp[0] != attOpReadByGroupRsp {
			break
		}
		itemLen := int(rsp[1])
		if itemLen < 6 {
			break
		}
		var lastEnd uint16
		for off := 2; off+itemLen <= len(rsp); off += itemLen {
			sh := binary.LittleEndian.Uint16(rsp[off : off+2])
			eh := binary.LittleEndian.Uint16(rsp[off+2 : off+4])
			u, ok := uuidFromATTBytes(rsp[off+4 : off+itemLen])
			if ok {
				services = append(services, &bluetoothpb.GattServiceInfo{
					StartHandle: uint32(sh),
					EndHandle:   uint32(eh),
					Uuid:        u,
					Primary:     true,
				})
			}
			lastEnd = eh
		}
		if lastEnd == 0 || lastEnd == 0xFFFF {
			break
		}
		start = lastEnd + 1
	}
	return services, nil
}

func (c *attClientBridge) discoverCharacteristics(svcStart, svcEnd uint16) ([]*bluetoothpb.GattCharacteristicInfo, error) {
	var chars []*bluetoothpb.GattCharacteristicInfo
	start := svcStart
	for start != 0 && start <= svcEnd {
		var req [7]byte
		req[0] = attOpReadByTypeReq
		binary.LittleEndian.PutUint16(req[1:3], start)
		binary.LittleEndian.PutUint16(req[3:5], svcEnd)
		binary.LittleEndian.PutUint16(req[5:7], attCharacteristicUUID)

		rsp, err := c.roundTrip(req[:])
		if err != nil {
			return nil, err
		}
		if len(rsp) >= 5 && rsp[0] == attOpErrorRsp {
			if rsp[4] == attErrAttrNotFound {
				break
			}
			return nil, fmt.Errorf("bluetooth: characteristic discovery error 0x%02x", rsp[4])
		}
		if len(rsp) < 2 || rsp[0] != attOpReadByTypeRsp {
			break
		}
		itemLen := int(rsp[1])
		if itemLen < 7 {
			break
		}
		var lastHdl uint16
		for off := 2; off+itemLen <= len(rsp); off += itemLen {
			declHdl := binary.LittleEndian.Uint16(rsp[off : off+2])
			props := rsp[off+2]
			valHdl := binary.LittleEndian.Uint16(rsp[off+3 : off+5])
			u, ok := uuidFromATTBytes(rsp[off+5 : off+itemLen])
			if ok {
				chars = append(chars, &bluetoothpb.GattCharacteristicInfo{
					DeclarationHandle: uint32(declHdl),
					ValueHandle:       uint32(valHdl),
					Uuid:              u,
					Properties:        uint32(props),
				})
			}
			lastHdl = declHdl
		}
		if lastHdl == 0 || lastHdl >= svcEnd {
			break
		}
		start = lastHdl + 1
	}
	return chars, nil
}

func (c *attClientBridge) discoverDescriptors(start, end uint16) ([]*bluetoothpb.GattDescriptorInfo, error) {
	var descs []*bluetoothpb.GattDescriptorInfo
	cur := start
	for cur != 0 && cur <= end {
		var req [5]byte
		req[0] = attOpFindInfoReq
		binary.LittleEndian.PutUint16(req[1:3], cur)
		binary.LittleEndian.PutUint16(req[3:5], end)

		rsp, err := c.roundTrip(req[:])
		if err != nil {
			return nil, err
		}
		if len(rsp) < 2 || rsp[0] != attOpFindInfoRsp {
			break
		}
		uuidLen := 2
		if rsp[1] == 0x02 {
			uuidLen = 16
		}
		step := 2 + uuidLen
		var lastHdl uint16
		for off := 2; off+step <= len(rsp); off += step {
			hdl := binary.LittleEndian.Uint16(rsp[off : off+2])
			u, ok := uuidFromATTBytes(rsp[off+2 : off+step])
			if ok {
				descs = append(descs, &bluetoothpb.GattDescriptorInfo{
					Handle: uint32(hdl),
					Uuid:   u,
				})
			}
			lastHdl = hdl
		}
		if lastHdl == 0 || lastHdl >= end {
			break
		}
		cur = lastHdl + 1
	}
	return descs, nil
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
			case pdu := <-c.notCh:
				if len(pdu) < 3 {
					continue
				}
				valHdl := binary.LittleEndian.Uint16(pdu[1:3])
				sendMu.Lock()
				peer := lastPeer
				_ = stream.Send(&bluetoothpb.GattServerResponse{
					Kind: &bluetoothpb.GattServerResponse_Notify{
						Notify: &bluetoothpb.GattServerNotify{
							RemoteAddress: peer,
							ValueHandle:   uint32(valHdl),
							Value:         pdu[3:],
							Indication:    pdu[0] == attOpHandleValueInd,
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
	hdl := uint16(req.GetHandle())
	off := uint16(req.GetOffset())

	switch op := req.Op.(type) {
	case *bluetoothpb.GattServerRequest_IsRead:
		var pdu []byte
		if off == 0 {
			pdu = []byte{attOpReadReq, byte(hdl), byte(hdl >> 8)}
		} else {
			pdu = []byte{attOpReadBlobReq, byte(hdl), byte(hdl >> 8), byte(off), byte(off >> 8)}
		}
		rsp, err := c.roundTrip(pdu)
		if err != nil || len(rsp) == 0 {
			return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: attErrUnlikely}
		}
		if rsp[0] == attOpErrorRsp && len(rsp) >= 5 {
			return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: uint32(rsp[4])}
		}
		return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: attErrSuccess, Value: rsp[1:]}

	case *bluetoothpb.GattServerRequest_Write:
		w := op.Write
		if !w.GetResponseNeeded() {
			pdu := make([]byte, 3+len(w.GetValue()))
			pdu[0] = attOpWriteCmd
			binary.LittleEndian.PutUint16(pdu[1:3], hdl)
			copy(pdu[3:], w.GetValue())
			if c.sendFn != nil {
				c.sendFn(pdu)
			}
			return nil
		}
		var pdu []byte
		if w.GetPreparedWrite() {
			pdu = make([]byte, 5+len(w.GetValue()))
			pdu[0] = attOpPrepareWriteReq
			binary.LittleEndian.PutUint16(pdu[1:3], hdl)
			binary.LittleEndian.PutUint16(pdu[3:5], off)
			copy(pdu[5:], w.GetValue())
		} else {
			pdu = make([]byte, 3+len(w.GetValue()))
			pdu[0] = attOpWriteReq
			binary.LittleEndian.PutUint16(pdu[1:3], hdl)
			copy(pdu[3:], w.GetValue())
		}
		rsp, err := c.roundTrip(pdu)
		if err != nil || len(rsp) == 0 {
			return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: attErrUnlikely}
		}
		if rsp[0] == attOpErrorRsp && len(rsp) >= 5 {
			return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: uint32(rsp[4])}
		}
		return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: attErrSuccess}

	case *bluetoothpb.GattServerRequest_ExecuteWrite:
		flag := byte(0x00)
		if op.ExecuteWrite {
			flag = 0x01
		}
		rsp, err := c.roundTrip([]byte{attOpExecuteWriteReq, flag})
		if err != nil || len(rsp) == 0 {
			return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: attErrUnlikely}
		}
		if rsp[0] == attOpErrorRsp && len(rsp) >= 5 {
			return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: uint32(rsp[4])}
		}
		return &bluetoothpb.GattServerReply{RequestId: req.GetRequestId(), AttStatus: attErrSuccess}
	}
	return nil
}
