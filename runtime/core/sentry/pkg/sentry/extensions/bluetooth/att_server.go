//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"sort"
	"sync"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

// Bluetooth ATT opcodes & error codes (Core Spec Vol 3, Part F).
const (
	attOpErrorRsp         = 0x01
	attOpExchangeMTUReq   = 0x02
	attOpExchangeMTURsp   = 0x03
	attOpFindInfoReq      = 0x04
	attOpFindInfoRsp      = 0x05
	attOpFindByTypeValReq = 0x06
	attOpFindByTypeValRsp = 0x07
	attOpReadByTypeReq    = 0x08
	attOpReadByTypeRsp    = 0x09
	attOpReadReq          = 0x0A
	attOpReadRsp          = 0x0B
	attOpReadBlobReq      = 0x0C
	attOpReadBlobRsp      = 0x0D
	attOpReadByGroupReq   = 0x10
	attOpReadByGroupRsp   = 0x11
	attOpWriteReq         = 0x12
	attOpWriteRsp         = 0x13
	attOpPrepareWriteReq  = 0x16
	attOpPrepareWriteRsp  = 0x17
	attOpExecuteWriteReq  = 0x18
	attOpExecuteWriteRsp  = 0x19
	attOpHandleValueNotif = 0x1B
	attOpHandleValueInd   = 0x1D
	attOpHandleValueConf  = 0x1E
	attOpWriteCmd         = 0x52

	attErrSuccess         = 0x00
	attErrInvalidHandle   = 0x01
	attErrReadNotPerm     = 0x02
	attErrWriteNotPerm    = 0x03
	attErrInvalidPDU      = 0x04
	attErrReqNotSupp      = 0x06
	attErrInvalidOffset   = 0x07
	attErrAuthorization   = 0x08
	attErrAttrNotFound    = 0x0A
	attErrUnlikely        = 0x0E
	attDefaultMTU         = 23
	attMaxMTU             = 517
	attPrimaryServiceUUID = 0x2800
	attSecondarySvcUUID   = 0x2801
	attCharacteristicUUID = 0x2803
	attCCCDUUID           = 0x2902
)

type attAttrKind uint8

const (
	attAttrStatic attAttrKind = iota
	attAttrCharValue
	attAttrDescriptor
	attAttrCCCD
)

type attAttr struct {
	handle      uint16
	endHandle   uint16
	typeBytes   []byte
	staticVal   []byte
	kind        attAttrKind
	charValHdl  uint16 // owning characteristic value handle for CCCD writes
	properties  uint8
	permissions uint32
}

type preparedWrite struct {
	handle uint16
	offset uint16
	data   []byte
}

// attServerBridge translates guest BlueZ ATT PDUs over L2CAP CID 4 into host
// Android GATT client RPCs and pushes Android notifications/indications back.
type attServerBridge struct {
	stack    *Stack
	connID   string
	peerAddr string
	peerBD   [6]byte
	peerType uint8
	sendFn   func([]byte)
	closeFn  func()

	mu            sync.Mutex
	closed        bool
	mtu           int
	attrs         []attAttr
	byHandle      map[uint16]*attAttr
	readCacheHdl  uint16
	readCacheVal  []byte
	prepared      []preparedWrite
	cccdState     map[uint16]uint16
	indConfirmCh  chan struct{}
	indConfirmMux sync.Mutex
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
	if mtu < attDefaultMTU {
		mtu = attDefaultMTU
	}
	attrs := buildATTTable(db)
	byHandle := make(map[uint16]*attAttr, len(attrs))
	for i := range attrs {
		byHandle[attrs[i].handle] = &attrs[i]
	}
	return &attServerBridge{
		stack:     stack,
		connID:    connID,
		peerAddr:  formatBDAddr(peerBD),
		peerBD:    peerBD,
		peerType:  peerType,
		sendFn:    sendFn,
		closeFn:   closeFn,
		mtu:       mtu,
		attrs:     attrs,
		byHandle:  byHandle,
		cccdState: make(map[uint16]uint16),
	}
}

func buildATTTable(db *bluetoothpb.GattDatabase) []attAttr {
	if db == nil {
		return nil
	}
	var attrs []attAttr
	for _, svc := range db.GetServices() {
		svcType := uuid16Bytes(attPrimaryServiceUUID)
		if !svc.GetPrimary() {
			svcType = uuid16Bytes(attSecondarySvcUUID)
		}
		svcUUID, ok := uuidToATTBytes(svc.GetUuid())
		if !ok {
			continue
		}
		attrs = append(attrs, attAttr{
			handle:    uint16(svc.GetStartHandle()),
			endHandle: uint16(svc.GetEndHandle()),
			typeBytes: svcType,
			staticVal: svcUUID,
			kind:      attAttrStatic,
		})
		for _, ch := range svc.GetCharacteristics() {
			chUUID, ok := uuidToATTBytes(ch.GetUuid())
			if !ok {
				continue
			}
			valHdl := uint16(ch.GetValueHandle())
			declVal := make([]byte, 3+len(chUUID))
			declVal[0] = byte(ch.GetProperties())
			binary.LittleEndian.PutUint16(declVal[1:3], valHdl)
			copy(declVal[3:], chUUID)
			attrs = append(attrs, attAttr{
				handle:    uint16(ch.GetDeclarationHandle()),
				endHandle: uint16(ch.GetDeclarationHandle()),
				typeBytes: uuid16Bytes(attCharacteristicUUID),
				staticVal: declVal,
				kind:      attAttrStatic,
			})
			attrs = append(attrs, attAttr{
				handle:      valHdl,
				endHandle:   valHdl,
				typeBytes:   chUUID,
				kind:        attAttrCharValue,
				properties:  uint8(ch.GetProperties()),
				permissions: ch.GetPermissions(),
			})
			for _, desc := range ch.GetDescriptors() {
				descUUID, ok := uuidToATTBytes(desc.GetUuid())
				if !ok {
					continue
				}
				kind := attAttrDescriptor
				if isUUID16(descUUID, attCCCDUUID) {
					kind = attAttrCCCD
				}
				attrs = append(attrs, attAttr{
					handle:      uint16(desc.GetHandle()),
					endHandle:   uint16(desc.GetHandle()),
					typeBytes:   descUUID,
					kind:        kind,
					charValHdl:  valHdl,
					permissions: desc.GetPermissions(),
				})
			}
		}
	}
	sort.Slice(attrs, func(i, j int) bool { return attrs[i].handle < attrs[j].handle })
	return attrs
}

func (b *attServerBridge) close() {
	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		return
	}
	b.closed = true
	b.mu.Unlock()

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

	b.stack.recordConnection(b.peerBD, b.peerType, false)
	if b.closeFn != nil {
		b.closeFn()
	}
}

func (b *attServerBridge) handlePDU(pdu []byte) {
	if len(pdu) == 0 {
		return
	}
	var rsp []byte
	switch pdu[0] {
	case attOpExchangeMTUReq:
		rsp = b.handleExchangeMTU(pdu)
	case attOpFindInfoReq:
		rsp = b.handleFindInfo(pdu)
	case attOpFindByTypeValReq:
		rsp = b.handleFindByTypeValue(pdu)
	case attOpReadByTypeReq:
		rsp = b.handleReadByType(pdu)
	case attOpReadReq:
		rsp = b.handleRead(pdu)
	case attOpReadBlobReq:
		rsp = b.handleReadBlob(pdu)
	case attOpReadByGroupReq:
		rsp = b.handleReadByGroupType(pdu)
	case attOpWriteReq:
		rsp = b.handleWriteReq(pdu)
	case attOpWriteCmd:
		b.handleWriteCmd(pdu)
		return
	case attOpPrepareWriteReq:
		rsp = b.handlePrepareWrite(pdu)
	case attOpExecuteWriteReq:
		rsp = b.handleExecuteWrite(pdu)
	case attOpHandleValueConf:
		b.indConfirmMux.Lock()
		if b.indConfirmCh != nil {
			close(b.indConfirmCh)
			b.indConfirmCh = nil
		}
		b.indConfirmMux.Unlock()
		return
	default:
		rsp = encodeATTError(pdu[0], 0, attErrReqNotSupp)
	}
	if len(rsp) > 0 && b.sendFn != nil {
		b.sendFn(rsp)
	}
}

func (b *attServerBridge) pushNotification(valueHandle uint16, data []byte, indication bool) {
	b.mu.Lock()
	if b.closed {
		b.mu.Unlock()
		return
	}
	mtu := b.mtu
	b.mu.Unlock()

	maxVal := mtu - 3
	if maxVal < 0 {
		maxVal = 0
	}
	if len(data) > maxVal {
		data = data[:maxVal]
	}
	op := byte(attOpHandleValueNotif)
	if indication {
		op = attOpHandleValueInd
	}
	pdu := make([]byte, 3+len(data))
	pdu[0] = op
	binary.LittleEndian.PutUint16(pdu[1:3], valueHandle)
	copy(pdu[3:], data)
	if b.sendFn != nil {
		b.sendFn(pdu)
	}
}

func (b *attServerBridge) handleExchangeMTU(pdu []byte) []byte {
	if len(pdu) != 3 {
		return encodeATTError(attOpExchangeMTUReq, 0, attErrInvalidPDU)
	}
	reqMTU := int(binary.LittleEndian.Uint16(pdu[1:3]))
	if reqMTU < attDefaultMTU {
		return encodeATTError(attOpExchangeMTUReq, 0, attErrInvalidPDU)
	}
	if reqMTU > attMaxMTU {
		reqMTU = attMaxMTU
	}

	negotiated := reqMTU
	ctx, cancel := b.stack.rpcContext()
	defer cancel()
	resp, err := b.stack.client.GattRequestMtu(ctx, &bluetoothpb.GattMtuRequest{
		SessionId: b.stack.sessionID,
		ConnId:    b.connID,
		Mtu:       uint32(reqMTU),
	})
	if err == nil && resp != nil && resp.GetMtu() >= attDefaultMTU {
		negotiated = int(resp.GetMtu())
	}
	if negotiated > reqMTU {
		negotiated = reqMTU
	}
	b.mu.Lock()
	b.mtu = negotiated
	b.mu.Unlock()

	var out [3]byte
	out[0] = attOpExchangeMTURsp
	binary.LittleEndian.PutUint16(out[1:3], uint16(negotiated))
	return out[:]
}

func (b *attServerBridge) handleFindInfo(pdu []byte) []byte {
	if len(pdu) != 5 {
		return encodeATTError(attOpFindInfoReq, 0, attErrInvalidPDU)
	}
	start := binary.LittleEndian.Uint16(pdu[1:3])
	end := binary.LittleEndian.Uint16(pdu[3:5])
	if start == 0 || start > end {
		return encodeATTError(attOpFindInfoReq, start, attErrInvalidHandle)
	}
	mtu := b.currentMTU()
	out := make([]byte, 2, mtu)
	out[0] = attOpFindInfoRsp
	var format byte
	for i := range b.attrs {
		a := &b.attrs[i]
		if a.handle < start {
			continue
		}
		if a.handle > end {
			break
		}
		itemFmt := byte(0x01)
		if len(a.typeBytes) == 16 {
			itemFmt = 0x02
		}
		if format == 0 {
			format = itemFmt
			out[1] = format
		} else if format != itemFmt {
			break
		}
		if len(out)+2+len(a.typeBytes) > mtu {
			break
		}
		out = binary.LittleEndian.AppendUint16(out, a.handle)
		out = append(out, a.typeBytes...)
	}
	if format == 0 {
		return encodeATTError(attOpFindInfoReq, start, attErrAttrNotFound)
	}
	return out
}

func (b *attServerBridge) handleFindByTypeValue(pdu []byte) []byte {
	if len(pdu) < 7 {
		return encodeATTError(attOpFindByTypeValReq, 0, attErrInvalidPDU)
	}
	start := binary.LittleEndian.Uint16(pdu[1:3])
	end := binary.LittleEndian.Uint16(pdu[3:5])
	if start == 0 || start > end {
		return encodeATTError(attOpFindByTypeValReq, start, attErrInvalidHandle)
	}
	wantType := pdu[5:7]
	wantVal := pdu[7:]
	mtu := b.currentMTU()
	out := make([]byte, 1, mtu)
	out[0] = attOpFindByTypeValRsp
	for i := range b.attrs {
		a := &b.attrs[i]
		if a.handle < start {
			continue
		}
		if a.handle > end {
			break
		}
		if !bytesEqual(a.typeBytes, wantType) || !bytesEqual(a.staticVal, wantVal) {
			continue
		}
		if len(out)+4 > mtu {
			break
		}
		out = binary.LittleEndian.AppendUint16(out, a.handle)
		out = binary.LittleEndian.AppendUint16(out, a.endHandle)
	}
	if len(out) == 1 {
		return encodeATTError(attOpFindByTypeValReq, start, attErrAttrNotFound)
	}
	return out
}

func (b *attServerBridge) handleReadByGroupType(pdu []byte) []byte {
	if len(pdu) != 7 && len(pdu) != 21 {
		return encodeATTError(attOpReadByGroupReq, 0, attErrInvalidPDU)
	}
	start := binary.LittleEndian.Uint16(pdu[1:3])
	end := binary.LittleEndian.Uint16(pdu[3:5])
	if start == 0 || start > end {
		return encodeATTError(attOpReadByGroupReq, start, attErrInvalidHandle)
	}
	groupUUID := pdu[5:]
	if !isUUID16(groupUUID, attPrimaryServiceUUID) && !isUUID16(groupUUID, attSecondarySvcUUID) {
		return encodeATTError(attOpReadByGroupReq, start, attErrAttrNotFound)
	}
	mtu := b.currentMTU()
	out := make([]byte, 2, mtu)
	out[0] = attOpReadByGroupRsp
	itemLen := 0
	for i := range b.attrs {
		a := &b.attrs[i]
		if a.handle < start {
			continue
		}
		if a.handle > end {
			break
		}
		if !bytesEqual(a.typeBytes, groupUUID) {
			continue
		}
		v := a.staticVal
		entryLen := 4 + len(v)
		if entryLen > mtu-2 {
			v = v[:mtu-6]
			entryLen = 4 + len(v)
		}
		if itemLen == 0 {
			itemLen = entryLen
			out[1] = byte(itemLen)
		} else if entryLen != itemLen {
			break
		}
		if len(out)+itemLen > mtu {
			break
		}
		out = binary.LittleEndian.AppendUint16(out, a.handle)
		out = binary.LittleEndian.AppendUint16(out, a.endHandle)
		out = append(out, v...)
	}
	if itemLen == 0 {
		return encodeATTError(attOpReadByGroupReq, start, attErrAttrNotFound)
	}
	return out
}

func (b *attServerBridge) handleReadByType(pdu []byte) []byte {
	if len(pdu) != 7 && len(pdu) != 21 {
		return encodeATTError(attOpReadByTypeReq, 0, attErrInvalidPDU)
	}
	start := binary.LittleEndian.Uint16(pdu[1:3])
	end := binary.LittleEndian.Uint16(pdu[3:5])
	if start == 0 || start > end {
		return encodeATTError(attOpReadByTypeReq, start, attErrInvalidHandle)
	}
	wantType := pdu[5:]
	mtu := b.currentMTU()
	out := make([]byte, 2, mtu)
	out[0] = attOpReadByTypeRsp
	itemLen := 0
	for i := range b.attrs {
		a := &b.attrs[i]
		if a.handle < start {
			continue
		}
		if a.handle > end {
			break
		}
		if !bytesEqual(a.typeBytes, wantType) {
			continue
		}
		val, attErr := b.readAttributeValue(a)
		if attErr != attErrSuccess {
			if itemLen == 0 {
				return encodeATTError(attOpReadByTypeReq, a.handle, attErr)
			}
			break
		}
		maxVal := min(mtu-4, 253)
		if len(val) > maxVal {
			val = val[:maxVal]
		}
		entryLen := 2 + len(val)
		if itemLen == 0 {
			itemLen = entryLen
			out[1] = byte(itemLen)
		} else if entryLen != itemLen {
			break
		}
		if len(out)+itemLen > mtu {
			break
		}
		out = binary.LittleEndian.AppendUint16(out, a.handle)
		out = append(out, val...)
	}
	if itemLen == 0 {
		return encodeATTError(attOpReadByTypeReq, start, attErrAttrNotFound)
	}
	return out
}

func (b *attServerBridge) handleRead(pdu []byte) []byte {
	if len(pdu) != 3 {
		return encodeATTError(attOpReadReq, 0, attErrInvalidPDU)
	}
	handle := binary.LittleEndian.Uint16(pdu[1:3])
	a, ok := b.byHandle[handle]
	if !ok {
		return encodeATTError(attOpReadReq, handle, attErrInvalidHandle)
	}
	val, attErr := b.readAttributeValue(a)
	if attErr != attErrSuccess {
		return encodeATTError(attOpReadReq, handle, attErr)
	}
	b.mu.Lock()
	b.readCacheHdl = handle
	b.readCacheVal = append([]byte(nil), val...)
	mtu := b.mtu
	b.mu.Unlock()

	if len(val) > mtu-1 {
		val = val[:mtu-1]
	}
	out := make([]byte, 1+len(val))
	out[0] = attOpReadRsp
	copy(out[1:], val)
	return out
}

func (b *attServerBridge) handleReadBlob(pdu []byte) []byte {
	if len(pdu) != 5 {
		return encodeATTError(attOpReadBlobReq, 0, attErrInvalidPDU)
	}
	handle := binary.LittleEndian.Uint16(pdu[1:3])
	offset := int(binary.LittleEndian.Uint16(pdu[3:5]))
	a, ok := b.byHandle[handle]
	if !ok {
		return encodeATTError(attOpReadBlobReq, handle, attErrInvalidHandle)
	}

	b.mu.Lock()
	cached := b.readCacheHdl == handle && b.readCacheVal != nil
	val := b.readCacheVal
	mtu := b.mtu
	b.mu.Unlock()

	if !cached || offset == 0 {
		var attErr byte
		val, attErr = b.readAttributeValue(a)
		if attErr != attErrSuccess {
			return encodeATTError(attOpReadBlobReq, handle, attErr)
		}
		b.mu.Lock()
		b.readCacheHdl = handle
		b.readCacheVal = append([]byte(nil), val...)
		b.mu.Unlock()
	}
	if offset > len(val) {
		return encodeATTError(attOpReadBlobReq, handle, attErrInvalidOffset)
	}
	part := val[offset:]
	if len(part) > mtu-1 {
		part = part[:mtu-1]
	}
	out := make([]byte, 1+len(part))
	out[0] = attOpReadBlobRsp
	copy(out[1:], part)
	return out
}

func (b *attServerBridge) readAttributeValue(a *attAttr) ([]byte, byte) {
	if a.kind == attAttrStatic {
		return a.staticVal, attErrSuccess
	}
	ctx, cancel := b.stack.rpcContext()
	defer cancel()
	resp, err := b.stack.client.GattRead(ctx, &bluetoothpb.GattReadRequest{
		SessionId: b.stack.sessionID,
		ConnId:    b.connID,
		Handle:    uint32(a.handle),
	})
	if err != nil {
		if a.kind == attAttrCCCD {
			b.mu.Lock()
			v := b.cccdState[a.handle]
			b.mu.Unlock()
			var buf [2]byte
			binary.LittleEndian.PutUint16(buf[:], v)
			return buf[:], attErrSuccess
		}
		return nil, attErrUnlikely
	}
	if st := byte(resp.GetAttStatus()); st != attErrSuccess {
		return nil, st
	}
	return resp.GetValue(), attErrSuccess
}

func (b *attServerBridge) handleWriteReq(pdu []byte) []byte {
	if len(pdu) < 3 {
		return encodeATTError(attOpWriteReq, 0, attErrInvalidPDU)
	}
	handle := binary.LittleEndian.Uint16(pdu[1:3])
	st := b.writeAttribute(handle, pdu[3:], false)
	if st != attErrSuccess {
		return encodeATTError(attOpWriteReq, handle, st)
	}
	return []byte{attOpWriteRsp}
}

func (b *attServerBridge) handleWriteCmd(pdu []byte) {
	if len(pdu) < 3 {
		return
	}
	handle := binary.LittleEndian.Uint16(pdu[1:3])
	_ = b.writeAttribute(handle, pdu[3:], true)
}

func (b *attServerBridge) handlePrepareWrite(pdu []byte) []byte {
	if len(pdu) < 5 {
		return encodeATTError(attOpPrepareWriteReq, 0, attErrInvalidPDU)
	}
	handle := binary.LittleEndian.Uint16(pdu[1:3])
	offset := binary.LittleEndian.Uint16(pdu[3:5])
	a, ok := b.byHandle[handle]
	if !ok {
		return encodeATTError(attOpPrepareWriteReq, handle, attErrInvalidHandle)
	}
	if a.kind == attAttrStatic {
		return encodeATTError(attOpPrepareWriteReq, handle, attErrWriteNotPerm)
	}
	part := append([]byte(nil), pdu[5:]...)
	b.mu.Lock()
	b.prepared = append(b.prepared, preparedWrite{handle: handle, offset: offset, data: part})
	b.mu.Unlock()

	rsp := make([]byte, len(pdu))
	copy(rsp, pdu)
	rsp[0] = attOpPrepareWriteRsp
	return rsp
}

func (b *attServerBridge) handleExecuteWrite(pdu []byte) []byte {
	if len(pdu) != 2 {
		return encodeATTError(attOpExecuteWriteReq, 0, attErrInvalidPDU)
	}
	flags := pdu[1]
	b.mu.Lock()
	queued := b.prepared
	b.prepared = nil
	b.mu.Unlock()

	if flags == 0x00 {
		return []byte{attOpExecuteWriteRsp}
	}
	if flags != 0x01 {
		return encodeATTError(attOpExecuteWriteReq, 0, attErrInvalidPDU)
	}
	// Reassemble fragments per handle in submission order.
	var order []uint16
	byHdl := make(map[uint16][]byte)
	for _, frag := range queued {
		buf, seen := byHdl[frag.handle]
		if !seen {
			order = append(order, frag.handle)
		}
		end := int(frag.offset) + len(frag.data)
		if end > len(buf) {
			grown := make([]byte, end)
			copy(grown, buf)
			buf = grown
		}
		copy(buf[frag.offset:], frag.data)
		byHdl[frag.handle] = buf
	}
	for _, hdl := range order {
		if st := b.writeAttribute(hdl, byHdl[hdl], false); st != attErrSuccess {
			return encodeATTError(attOpExecuteWriteReq, hdl, st)
		}
	}
	return []byte{attOpExecuteWriteRsp}
}

func (b *attServerBridge) writeAttribute(handle uint16, value []byte, withoutResponse bool) byte {
	a, ok := b.byHandle[handle]
	if !ok {
		return attErrInvalidHandle
	}
	if a.kind == attAttrStatic {
		return attErrWriteNotPerm
	}
	ctx, cancel := b.stack.rpcContext()
	defer cancel()

	if a.kind == attAttrCCCD {
		if len(value) != 2 {
			return attErrInvalidPDU
		}
		bits := binary.LittleEndian.Uint16(value)
		resp, err := b.stack.client.GattSetNotify(ctx, &bluetoothpb.GattNotifyRequest{
			SessionId:   b.stack.sessionID,
			ConnId:      b.connID,
			ValueHandle: uint32(a.charValHdl),
			Notify:      bits&0x0001 != 0,
			Indicate:    bits&0x0002 != 0,
		})
		if err != nil {
			return attErrUnlikely
		}
		if st := byte(resp.GetAttStatus()); st != attErrSuccess {
			return st
		}
		b.mu.Lock()
		b.cccdState[handle] = bits
		b.mu.Unlock()
		return attErrSuccess
	}

	resp, err := b.stack.client.GattWrite(ctx, &bluetoothpb.GattWriteRequest{
		SessionId:       b.stack.sessionID,
		ConnId:          b.connID,
		Handle:          uint32(handle),
		Value:           value,
		WithoutResponse: withoutResponse,
	})
	if err != nil {
		return attErrUnlikely
	}
	return byte(resp.GetAttStatus())
}

func (b *attServerBridge) currentMTU() int {
	b.mu.Lock()
	defer b.mu.Unlock()
	return b.mtu
}

func encodeATTError(reqOp byte, handle uint16, errCode byte) []byte {
	var out [5]byte
	out[0] = attOpErrorRsp
	out[1] = reqOp
	binary.LittleEndian.PutUint16(out[2:4], handle)
	out[4] = errCode
	return out[:]
}

func uuid16Bytes(u uint16) []byte {
	var b [2]byte
	binary.LittleEndian.PutUint16(b[:], u)
	return b[:]
}

func isUUID16(b []byte, want uint16) bool {
	if len(b) == 2 {
		return binary.LittleEndian.Uint16(b) == want
	}
	if len(b) == 16 {
		if u, ok := uuidFromATTBytes(b); ok {
			if s16, ok := uuidToShort16(u); ok {
				return s16 == want
			}
		}
	}
	return false
}

func bytesEqual(a, b []byte) bool {
	if len(a) != len(b) {
		return false
	}
	for i := range a {
		if a[i] != b[i] {
			return false
		}
	}
	return true
}

func peerBDAddrTypeDefault(addrType uint8) uint8 {
	if addrType == linux.BDADDR_BREDR {
		return linux.BDADDR_LE_PUBLIC
	}
	return addrType
}
