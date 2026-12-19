//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"encoding/binary"
	"io"
	"sync"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"github.com/go-ble/ble"
	"github.com/go-ble/ble/linux/att"
)

// pduConn adapts an in-memory ATT PDU callback pair to ble.Conn so both
// att.Server and gatt.Client can run directly over L2CAP CID 4 sockets.
type pduConn struct {
	rxCh      chan []byte
	txFn      func([]byte)
	done      chan struct{}
	closeOnce sync.Once

	mu         sync.RWMutex
	ctx        stdctx.Context
	rxMTU      int
	txMTU      int
	localAddr  ble.Addr
	remoteAddr ble.Addr
}

func newPDUConn(rxMTU, txMTU int, localAddr, remoteAddr string, txFn func([]byte)) *pduConn {
	return &pduConn{
		rxCh:       make(chan []byte, 64),
		txFn:       txFn,
		done:       make(chan struct{}),
		ctx:        stdctx.Background(),
		rxMTU:      rxMTU,
		txMTU:      txMTU,
		localAddr:  ble.NewAddr(localAddr),
		remoteAddr: ble.NewAddr(remoteAddr),
	}
}

func (c *pduConn) feed(pdu []byte) {
	if len(pdu) == 0 {
		return
	}
	cp := append([]byte(nil), pdu...)
	select {
	case c.rxCh <- cp:
	case <-c.done:
	}
}

func (c *pduConn) Read(b []byte) (int, error) {
	select {
	case pdu := <-c.rxCh:
		return copy(b, pdu), nil
	case <-c.done:
		return 0, io.EOF
	}
}

func (c *pduConn) Write(b []byte) (int, error) {
	select {
	case <-c.done:
		return 0, io.ErrClosedPipe
	default:
	}
	if c.txFn != nil {
		c.txFn(append([]byte(nil), b...))
	}
	return len(b), nil
}

func (c *pduConn) Close() error {
	c.closeOnce.Do(func() { close(c.done) })
	return nil
}

func (c *pduConn) Context() stdctx.Context {
	c.mu.RLock()
	defer c.mu.RUnlock()
	return c.ctx
}

func (c *pduConn) SetContext(ctx stdctx.Context) {
	c.mu.Lock()
	c.ctx = ctx
	c.mu.Unlock()
}

func (c *pduConn) LocalAddr() ble.Addr           { return c.localAddr }
func (c *pduConn) RemoteAddr() ble.Addr          { return c.remoteAddr }
func (*pduConn) ReadRSSI() int                   { return 0 }
func (c *pduConn) Disconnected() <-chan struct{} { return c.done }

func (c *pduConn) RxMTU() int {
	c.mu.RLock()
	defer c.mu.RUnlock()
	return c.rxMTU
}

func (c *pduConn) SetRxMTU(mtu int) {
	c.mu.Lock()
	c.rxMTU = mtu
	c.mu.Unlock()
}

func (c *pduConn) TxMTU() int {
	c.mu.RLock()
	defer c.mu.RUnlock()
	return c.txMTU
}

func (c *pduConn) SetTxMTU(mtu int) {
	c.mu.Lock()
	c.txMTU = mtu
	c.mu.Unlock()
}

const writeCmdQueueDepth = 16

type writeCmdOp struct {
	handle uint16
	value  []byte
	done   chan struct{}
}

// attServerBridge adapts github.com/go-ble/ble/linux/att.Server to translate
// guest BlueZ ATT PDUs over L2CAP CID 4 into host Android GATT client RPCs.
type attServerBridge struct {
	stack    *Stack
	connID   string
	peerAddr string
	peerBD   [6]byte
	peerType uint8
	closeFn  func()

	conn       *pduConn
	srv        *att.Server
	writeCmdCh chan writeCmdOp

	mu           sync.Mutex
	closed       bool
	mtu          int
	readCacheHdl uint16
	readCacheVal []byte
	cccdState    map[uint16]uint16
}

func newATTServerBridge(
	stack *Stack,
	connID string,
	peerBD [6]byte,
	peerType uint8,
	mtu int,
	db *bluetoothpb.GattDatabase,
	sendFn func([]byte),
	closeFn func(),
) *attServerBridge {
	if mtu < ble.DefaultMTU {
		mtu = ble.DefaultMTU
	}
	b := &attServerBridge{
		stack:      stack,
		connID:     connID,
		peerAddr:   formatBDAddr(peerBD),
		peerBD:     peerBD,
		peerType:   peerType,
		closeFn:    closeFn,
		writeCmdCh: make(chan writeCmdOp, writeCmdQueueDepth),
		mtu:        mtu,
		cccdState:  make(map[uint16]uint16),
	}
	b.conn = newPDUConn(ble.MaxMTU, ble.DefaultMTU, formatBDAddr(stack.controllerBDAddr()), b.peerAddr, sendFn)
	attDB := att.NewHandleDB(b.buildATTSpecs(db))
	srv, _ := att.NewServer(attDB, b.conn)
	srv.SetExchangeMTUHandler(b.handleExchangeMTU)
	b.srv = srv
	go b.runWriteCmdWorker()
	go srv.Loop()
	return b
}

func (b *attServerBridge) buildATTSpecs(db *bluetoothpb.GattDatabase) []att.AttrSpec {
	if db == nil {
		return nil
	}
	var specs []att.AttrSpec
	for _, svc := range db.GetServices() {
		svcType := ble.PrimaryServiceUUID
		if !svc.GetPrimary() {
			svcType = ble.SecondaryServiceUUID
		}
		svcUUID, ok := uuidToATTBytes(svc.GetUuid())
		if !ok {
			continue
		}
		specs = append(specs, att.AttrSpec{
			Handle:    uint16(svc.GetStartHandle()),
			EndHandle: uint16(svc.GetEndHandle()),
			Type:      svcType,
			Value:     svcUUID,
		})
		for _, ch := range svc.GetCharacteristics() {
			specs = b.appendCharacteristicSpecs(specs, ch)
		}
	}
	return specs
}

func (b *attServerBridge) appendCharacteristicSpecs(specs []att.AttrSpec, ch *bluetoothpb.GattCharacteristicInfo) []att.AttrSpec {
	chUUID, ok := uuidToATTBytes(ch.GetUuid())
	if !ok {
		return specs
	}
	valHdl := uint16(ch.GetValueHandle())
	declVal := make([]byte, 3+len(chUUID))
	declVal[0] = byte(ch.GetProperties())
	binary.LittleEndian.PutUint16(declVal[1:3], valHdl)
	copy(declVal[3:], chUUID)

	specs = append(specs,
		att.AttrSpec{
			Handle: uint16(ch.GetDeclarationHandle()),
			Type:   ble.CharacteristicUUID,
			Value:  declVal,
		},
		att.AttrSpec{
			Handle:       valHdl,
			Type:         ble.UUID(chUUID),
			ReadHandler:  b.makeReadHandler(valHdl, false),
			WriteHandler: b.makeWriteHandler(valHdl, 0, false),
		},
	)
	for _, desc := range ch.GetDescriptors() {
		descUUID, ok := uuidToATTBytes(desc.GetUuid())
		if !ok {
			continue
		}
		descHdl := uint16(desc.GetHandle())
		isCCCD := ble.UUID(descUUID).Equal(ble.ClientCharacteristicConfigUUID)
		specs = append(specs, att.AttrSpec{
			Handle:       descHdl,
			Type:         ble.UUID(descUUID),
			ReadHandler:  b.makeReadHandler(descHdl, isCCCD),
			WriteHandler: b.makeWriteHandler(descHdl, valHdl, isCCCD),
		})
	}
	return specs
}

func (b *attServerBridge) close() {
	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		return
	}
	b.closed = true
	b.mu.Unlock()

	_ = b.conn.Close()
	b.stack.unregisterGattSession(b.connID)
	ctx, cancel := b.stack.rpcContext()
	defer cancel()
	_, _ = b.stack.client.GattDisconnect(ctx, &bluetoothpb.GattConnRef{
		SessionId: b.stack.sessionID,
		ConnId:    b.connID,
	})
	b.stack.recordConnection(b.peerBD, b.peerType, false)
	if b.closeFn != nil {
		b.closeFn()
	}
}

func (b *attServerBridge) onHostDisconnect(_ uint8) {
	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		return
	}
	b.closed = true
	b.mu.Unlock()

	_ = b.conn.Close()
	b.stack.recordConnection(b.peerBD, b.peerType, false)
	if b.closeFn != nil {
		b.closeFn()
	}
}

func (b *attServerBridge) handlePDU(pdu []byte) {
	b.conn.feed(pdu)
}

func (b *attServerBridge) pushNotification(valueHandle uint16, data []byte, indication bool) {
	b.mu.Lock()
	closed := b.closed
	b.mu.Unlock()
	if closed {
		return
	}
	if indication {
		payload := append([]byte(nil), data...)
		go func() {
			_, _ = b.srv.SendIndication(valueHandle, payload)
		}()
		return
	}
	_, _ = b.srv.SendNotification(valueHandle, data)
}

func (b *attServerBridge) handleExchangeMTU(clientMTU uint16) uint16 {
	reqMTU := min(int(clientMTU), ble.MaxMTU)
	negotiated := reqMTU
	ctx, cancel := b.stack.rpcContext()
	defer cancel()
	resp, err := b.stack.client.GattRequestMtu(ctx, &bluetoothpb.GattMtuRequest{
		SessionId: b.stack.sessionID,
		ConnId:    b.connID,
		Mtu:       uint32(reqMTU),
	})
	if err == nil && resp != nil && resp.GetMtu() >= ble.DefaultMTU {
		negotiated = min(int(resp.GetMtu()), reqMTU)
	}
	b.mu.Lock()
	b.mtu = negotiated
	b.mu.Unlock()
	return uint16(negotiated)
}

func (b *attServerBridge) makeReadHandler(handle uint16, isCCCD bool) ble.ReadHandler {
	return ble.ReadHandlerFunc(func(req ble.Request, rsp ble.ResponseWriter) {
		offset := req.Offset()
		val, st := b.readAttribute(handle, isCCCD, offset == 0)
		if st != ble.ErrSuccess {
			rsp.SetStatus(st)
			return
		}
		if offset > len(val) {
			rsp.SetStatus(ble.ErrInvalidOffset)
			return
		}
		part := val[offset:]
		if len(part) > rsp.Cap() {
			part = part[:rsp.Cap()]
		}
		_, _ = rsp.Write(part)
	})
}

func (b *attServerBridge) runWriteCmdWorker() {
	for {
		select {
		case <-b.conn.Disconnected():
			return
		case op := <-b.writeCmdCh:
			if op.done != nil {
				close(op.done)
				continue
			}
			ctx, cancel := b.stack.rpcContext()
			_, _ = b.stack.client.GattWrite(ctx, &bluetoothpb.GattWriteRequest{
				SessionId:       b.stack.sessionID,
				ConnId:          b.connID,
				Handle:          uint32(op.handle),
				Value:           op.value,
				WithoutResponse: true,
			})
			cancel()
		}
	}
}

func (b *attServerBridge) flushWriteCmds() {
	done := make(chan struct{})
	select {
	case b.writeCmdCh <- writeCmdOp{done: done}:
	case <-b.conn.Disconnected():
		return
	}
	select {
	case <-done:
	case <-b.conn.Disconnected():
	}
}

func (b *attServerBridge) readAttribute(handle uint16, isCCCD, forceFetch bool) ([]byte, ble.ATTError) {
	b.flushWriteCmds()
	if !forceFetch {
		b.mu.Lock()
		if b.readCacheHdl == handle && b.readCacheVal != nil {
			val := b.readCacheVal
			b.mu.Unlock()
			return val, ble.ErrSuccess
		}
		b.mu.Unlock()
	}

	ctx, cancel := b.stack.rpcContext()
	defer cancel()
	resp, err := b.stack.client.GattRead(ctx, &bluetoothpb.GattReadRequest{
		SessionId: b.stack.sessionID,
		ConnId:    b.connID,
		Handle:    uint32(handle),
	})
	if err != nil {
		if isCCCD {
			b.mu.Lock()
			bits := b.cccdState[handle]
			b.mu.Unlock()
			var buf [2]byte
			binary.LittleEndian.PutUint16(buf[:], bits)
			return buf[:], ble.ErrSuccess
		}
		return nil, ble.ErrUnlikely
	}
	if st := ble.ATTError(resp.GetAttStatus()); st != ble.ErrSuccess {
		return nil, st
	}
	val := append([]byte(nil), resp.GetValue()...)
	b.mu.Lock()
	b.readCacheHdl = handle
	b.readCacheVal = val
	b.mu.Unlock()
	return val, ble.ErrSuccess
}

func (b *attServerBridge) makeWriteHandler(handle, charValHdl uint16, isCCCD bool) ble.WriteHandler {
	return ble.WriteHandlerFunc(func(req ble.Request, rsp ble.ResponseWriter) {
		withoutResponse := false
		if wcr, ok := req.(ble.WriteCommandRequest); ok {
			withoutResponse = wcr.WithoutResponse()
		}
		rsp.SetStatus(b.writeAttribute(handle, charValHdl, isCCCD, req.Data(), withoutResponse))
	})
}

func (b *attServerBridge) writeAttribute(handle, charValHdl uint16, isCCCD bool, value []byte, withoutResponse bool) ble.ATTError {
	b.mu.Lock()
	if b.readCacheHdl == handle {
		b.readCacheHdl = 0
		b.readCacheVal = nil
	}
	b.mu.Unlock()

	if withoutResponse && !isCCCD {
		select {
		case b.writeCmdCh <- writeCmdOp{handle: handle, value: append([]byte(nil), value...)}:
		case <-b.conn.Disconnected():
		}
		return ble.ErrSuccess
	}
	b.flushWriteCmds()

	ctx, cancel := b.stack.rpcContext()
	defer cancel()

	if isCCCD {
		if len(value) != 2 {
			return ble.ErrInvalidPDU
		}
		bits := binary.LittleEndian.Uint16(value)
		resp, err := b.stack.client.GattSetNotify(ctx, &bluetoothpb.GattNotifyRequest{
			SessionId:   b.stack.sessionID,
			ConnId:      b.connID,
			ValueHandle: uint32(charValHdl),
			Notify:      bits&0x0001 != 0,
			Indicate:    bits&0x0002 != 0,
		})
		if err != nil {
			return ble.ErrUnlikely
		}
		if st := ble.ATTError(resp.GetAttStatus()); st != ble.ErrSuccess {
			return st
		}
		b.mu.Lock()
		b.cccdState[handle] = bits
		b.mu.Unlock()
		return ble.ErrSuccess
	}

	resp, err := b.stack.client.GattWrite(ctx, &bluetoothpb.GattWriteRequest{
		SessionId:       b.stack.sessionID,
		ConnId:          b.connID,
		Handle:          uint32(handle),
		Value:           value,
		WithoutResponse: withoutResponse,
	})
	if err != nil {
		return ble.ErrUnlikely
	}
	return ble.ATTError(resp.GetAttStatus())
}

func (b *attServerBridge) currentMTU() int {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.mtu
}
