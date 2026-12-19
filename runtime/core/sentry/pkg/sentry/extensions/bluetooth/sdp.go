//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"fmt"
)

// Bluetooth SDP PDU identifiers (Core Spec Vol 3, Part B, Section 4.2).
const (
	sdpErrorRsp         = 0x01
	sdpSvcSearchReq     = 0x02
	sdpSvcSearchRsp     = 0x03
	sdpSvcAttrReq       = 0x04
	sdpSvcAttrRsp       = 0x05
	sdpSvcSearchAttrReq = 0x06
	sdpSvcSearchAttrRsp = 0x07

	sdpErrInvalidSyntax = 0x0003
	sdpErrInvalidPDU    = 0x0004
	sdpErrInvalidCont   = 0x0005

	sdpAttrServiceRecordHandle = 0x0000
	sdpAttrServiceClassIDList  = 0x0001
	sdpAttrProtocolDescList    = 0x0004
	sdpAttrBrowseGroupList     = 0x0005
	sdpAttrServiceName         = 0x0100

	sdpUUIDL2CAP       uint16 = 0x0100
	sdpUUIDRFCOMM      uint16 = 0x0003
	sdpUUIDPublicGroup uint16 = 0x1002
)

type sdpChannelBinding struct {
	uuid    string
	channel uint8
}

type sdpRecord struct {
	handle  uint32
	uuid    string
	channel uint8
	encoded []byte
}

// sdpResponder answers read-only Bluetooth SDP queries on L2CAP PSM 1 using
// synthetic service records built from Android's BluetoothDevice.getUuids().
type sdpResponder struct {
	records []sdpRecord
	contBuf map[uint16][]byte
}

func newSDPResponder(bindings []sdpChannelBinding) *sdpResponder {
	recs := make([]sdpRecord, 0, len(bindings))
	for i, b := range bindings {
		hdl := uint32(0x10001 + i)
		recs = append(recs, sdpRecord{
			handle:  hdl,
			uuid:    b.uuid,
			channel: b.channel,
			encoded: buildSDPRecordBytes(hdl, b.uuid, b.channel),
		})
	}
	return &sdpResponder{
		records: recs,
		contBuf: make(map[uint16][]byte),
	}
}

func (r *sdpResponder) handlePDU(pdu []byte) []byte {
	if len(pdu) < 5 {
		return encodeSDPError(0, sdpErrInvalidPDU)
	}
	pduID := pdu[0]
	txnID := binary.BigEndian.Uint16(pdu[1:3])
	paramLen := int(binary.BigEndian.Uint16(pdu[3:5]))
	if len(pdu) < 5+paramLen {
		return encodeSDPError(txnID, sdpErrInvalidPDU)
	}
	params := pdu[5 : 5+paramLen]

	switch pduID {
	case sdpSvcSearchReq:
		return r.handleSvcSearch(txnID, params)
	case sdpSvcAttrReq:
		return r.handleSvcAttr(txnID, params)
	case sdpSvcSearchAttrReq:
		return r.handleSvcSearchAttr(txnID, params)
	default:
		return encodeSDPError(txnID, sdpErrInvalidSyntax)
	}
}

func (r *sdpResponder) handleSvcSearch(txnID uint16, params []byte) []byte {
	uuids, next, ok := parseSDPSeqUUIDs(params)
	if !ok || next+3 > len(params) {
		return encodeSDPError(txnID, sdpErrInvalidSyntax)
	}
	maxCount := int(binary.BigEndian.Uint16(params[next : next+2]))
	matched := r.matchRecords(uuids)
	if len(matched) > maxCount {
		matched = matched[:maxCount]
	}
	payload := make([]byte, 4+4*len(matched)+1)
	binary.BigEndian.PutUint16(payload[0:2], uint16(len(matched)))
	binary.BigEndian.PutUint16(payload[2:4], uint16(len(matched)))
	for i, rec := range matched {
		binary.BigEndian.PutUint32(payload[4+4*i:8+4*i], rec.handle)
	}
	payload[len(payload)-1] = 0 // ContinuationState length = 0
	return encodeSDPPDU(sdpSvcSearchRsp, txnID, payload)
}

func (r *sdpResponder) handleSvcAttr(txnID uint16, params []byte) []byte {
	if len(params) < 7 {
		return encodeSDPError(txnID, sdpErrInvalidSyntax)
	}
	hdl := binary.BigEndian.Uint32(params[0:4])
	maxBytes := int(binary.BigEndian.Uint16(params[4:6]))
	next, ok := skipSDPDataElement(params, 6)
	if !ok || next >= len(params) {
		return encodeSDPError(txnID, sdpErrInvalidSyntax)
	}
	contLen := int(params[next])
	if next+1+contLen > len(params) {
		return encodeSDPError(txnID, sdpErrInvalidCont)
	}
	var full []byte
	for _, rec := range r.records {
		if rec.handle == hdl {
			full = rec.encoded
			break
		}
	}
	if full == nil {
		full = encodeSDPSeq(nil)
	}
	return r.paginatedAttrResponse(sdpSvcAttrRsp, txnID, full, maxBytes, params[next+1:next+1+contLen])
}

func (r *sdpResponder) handleSvcSearchAttr(txnID uint16, params []byte) []byte {
	uuids, next, ok := parseSDPSeqUUIDs(params)
	if !ok || next+2 > len(params) {
		return encodeSDPError(txnID, sdpErrInvalidSyntax)
	}
	maxBytes := int(binary.BigEndian.Uint16(params[next : next+2]))
	attrEnd, ok := skipSDPDataElement(params, next+2)
	if !ok || attrEnd >= len(params) {
		return encodeSDPError(txnID, sdpErrInvalidSyntax)
	}
	contLen := int(params[attrEnd])
	if attrEnd+1+contLen > len(params) {
		return encodeSDPError(txnID, sdpErrInvalidCont)
	}

	var body []byte
	for _, rec := range r.matchRecords(uuids) {
		body = append(body, rec.encoded...)
	}
	full := encodeSDPSeq(body)
	return r.paginatedAttrResponse(sdpSvcSearchAttrRsp, txnID, full, maxBytes, params[attrEnd+1:attrEnd+1+contLen])
}

func (*sdpResponder) paginatedAttrResponse(pduID byte, txnID uint16, full []byte, maxBytes int, cont []byte) []byte {
	if maxBytes < 7 {
		maxBytes = 7
	}
	offset := 0
	if len(cont) == 2 {
		offset = int(binary.BigEndian.Uint16(cont))
	} else if len(cont) != 0 {
		return encodeSDPError(txnID, sdpErrInvalidCont)
	}
	if offset > len(full) {
		return encodeSDPError(txnID, sdpErrInvalidCont)
	}
	end := min(offset+maxBytes, len(full))
	chunk := full[offset:end]
	hasMore := end < len(full)

	contSize := 0
	if hasMore {
		contSize = 2
	}
	payload := make([]byte, 2+len(chunk)+1+contSize)
	binary.BigEndian.PutUint16(payload[0:2], uint16(len(chunk)))
	copy(payload[2:], chunk)
	payload[2+len(chunk)] = byte(contSize)
	if hasMore {
		binary.BigEndian.PutUint16(payload[3+len(chunk):], uint16(end))
	}
	return encodeSDPPDU(pduID, txnID, payload)
}

func (r *sdpResponder) matchRecords(uuids []string) []sdpRecord {
	if len(uuids) == 0 {
		return r.records
	}
	var out []sdpRecord
	for _, rec := range r.records {
		if recordMatchesAnyUUID(rec, uuids) {
			out = append(out, rec)
		}
	}
	return out
}

func recordMatchesAnyUUID(rec sdpRecord, query []string) bool {
	for _, q := range query {
		if q == normalizeUUID("1002") || q == normalizeUUID("0100") || q == normalizeUUID("0003") || q == rec.uuid {
			return true
		}
	}
	return false
}

func buildSDPRecordBytes(handle uint32, uuidStr string, channel uint8) []byte {
	var body []byte
	// 0x0000: ServiceRecordHandle (uint32)
	body = append(body, encodeSDPUint16(sdpAttrServiceRecordHandle)...)
	body = append(body, encodeSDPUint32(handle)...)

	// 0x0001: ServiceClassIDList
	body = append(body, encodeSDPUint16(sdpAttrServiceClassIDList)...)
	body = append(body, encodeSDPSeq(encodeSDPUUID(uuidStr))...)

	// 0x0004: ProtocolDescriptorList = [[L2CAP], [RFCOMM, channel]]
	l2capDesc := encodeSDPSeq(encodeSDPUUID16(sdpUUIDL2CAP))
	rfcommDesc := encodeSDPSeq(append(encodeSDPUUID16(sdpUUIDRFCOMM), encodeSDPUint8(channel)...))
	body = append(body, encodeSDPUint16(sdpAttrProtocolDescList)...)
	body = append(body, encodeSDPSeq(append(l2capDesc, rfcommDesc...))...)

	// 0x0005: BrowseGroupList = [PublicBrowseRoot]
	body = append(body, encodeSDPUint16(sdpAttrBrowseGroupList)...)
	body = append(body, encodeSDPSeq(encodeSDPUUID16(sdpUUIDPublicGroup))...)

	// 0x0100: ServiceName
	name := fmt.Sprintf("RFCOMM Channel %d", channel)
	body = append(body, encodeSDPUint16(sdpAttrServiceName)...)
	body = append(body, encodeSDPString(name)...)

	return encodeSDPSeq(body)
}

func encodeSDPPDU(pduID byte, txnID uint16, params []byte) []byte {
	out := make([]byte, 5+len(params))
	out[0] = pduID
	binary.BigEndian.PutUint16(out[1:3], txnID)
	binary.BigEndian.PutUint16(out[3:5], uint16(len(params)))
	copy(out[5:], params)
	return out
}

func encodeSDPError(txnID, code uint16) []byte {
	var p [2]byte
	binary.BigEndian.PutUint16(p[:], code)
	return encodeSDPPDU(sdpErrorRsp, txnID, p[:])
}

func encodeSDPUint8(v uint8) []byte { return []byte{0x08, v} }

func encodeSDPUint16(v uint16) []byte { return []byte{0x09, byte(v >> 8), byte(v)} }

func encodeSDPUint32(v uint32) []byte {
	return []byte{0x0A, byte(v >> 24), byte(v >> 16), byte(v >> 8), byte(v)}
}

func encodeSDPUUID16(u uint16) []byte { return []byte{0x19, byte(u >> 8), byte(u)} }

func encodeSDPUUID(uuidStr string) []byte {
	norm := normalizeUUID(uuidStr)
	if u16, ok := uuidToShort16(norm); ok {
		return encodeSDPUUID16(u16)
	}
	if be, ok := uuidToBigEndian16(norm); ok {
		out := make([]byte, 17)
		out[0] = 0x1C // UUID128
		copy(out[1:], be[:])
		return out
	}
	return encodeSDPUUID16(0x1101)
}

func encodeSDPString(s string) []byte {
	out := make([]byte, 2+len(s))
	out[0] = 0x25 // Text string with 1-byte length
	out[1] = byte(len(s))
	copy(out[2:], s)
	return out
}

func encodeSDPSeq(body []byte) []byte {
	if len(body) < 256 {
		out := make([]byte, 2+len(body))
		out[0] = 0x35
		out[1] = byte(len(body))
		copy(out[2:], body)
		return out
	}
	out := make([]byte, 3+len(body))
	out[0] = 0x36
	binary.BigEndian.PutUint16(out[1:3], uint16(len(body)))
	copy(out[3:], body)
	return out
}

func parseSDPSeqUUIDs(b []byte) ([]string, int, bool) {
	body, next, ok := readSDPDataElementBody(b, 0)
	if !ok {
		return nil, 0, false
	}
	var out []string
	off := 0
	for off < len(body) {
		elemType := body[off] >> 3
		val, nextOff, ok := readSDPDataElementBody(body, off)
		if !ok {
			return nil, 0, false
		}
		if elemType == 3 { // UUID
			switch len(val) {
			case 2:
				u16 := binary.BigEndian.Uint16(val)
				out = append(out, normalizeUUID(fmt.Sprintf("%04x", u16)))
			case 4:
				u32 := binary.BigEndian.Uint32(val)
				out = append(out, normalizeUUID(fmt.Sprintf("%08x", u32)))
			case 16:
				var be [16]byte
				copy(be[:], val)
				out = append(out, formatBigEndianUUID(be))
			}
		}
		off = nextOff
	}
	return out, next, true
}

func skipSDPDataElement(b []byte, off int) (int, bool) {
	_, next, ok := readSDPDataElementBody(b, off)
	return next, ok
}

func readSDPDataElementBody(b []byte, off int) ([]byte, int, bool) {
	if off >= len(b) {
		return nil, 0, false
	}
	desc := b[off]
	sizeIdx := desc & 0x07
	off++
	var dataLen int
	switch sizeIdx {
	case 0:
		if desc>>3 == 0 {
			dataLen = 0
		} else {
			dataLen = 1
		}
	case 1:
		dataLen = 2
	case 2:
		dataLen = 4
	case 3:
		dataLen = 8
	case 4:
		dataLen = 16
	case 5:
		if off+1 > len(b) {
			return nil, 0, false
		}
		dataLen = int(b[off])
		off++
	case 6:
		if off+2 > len(b) {
			return nil, 0, false
		}
		dataLen = int(binary.BigEndian.Uint16(b[off : off+2]))
		off += 2
	case 7:
		if off+4 > len(b) {
			return nil, 0, false
		}
		dataLen = int(binary.BigEndian.Uint32(b[off : off+4]))
		off += 4
	}
	if off+dataLen > len(b) {
		return nil, 0, false
	}
	return b[off : off+dataLen], off + dataLen, true
}
