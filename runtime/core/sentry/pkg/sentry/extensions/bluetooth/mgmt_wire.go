//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"strings"
)

// Linux MGMT protocol constants (include/net/bluetooth/mgmt.h, version 1.19).
const (
	mgmtVersion  = 1
	mgmtRevision = 19

	mgmtHeaderSize       = 6
	mgmtMaxNameLen       = 249
	mgmtMaxShortNameLen  = 11
	mgmtAddrInfoSize     = 7
	mgmtManufacturerCode = 0x00E0 // Google
	mgmtBTVersion52      = 0x0B

	mgmtStatusSuccess          = 0x00
	mgmtStatusUnknownCommand   = 0x01
	mgmtStatusFailed           = 0x03
	mgmtStatusRejected         = 0x0b
	mgmtStatusNotSupported     = 0x0c
	mgmtStatusInvalidParams    = 0x0d
	mgmtStatusNotPowered       = 0x0f
	mgmtStatusInvalidIndex     = 0x11
	mgmtStatusRFKilled         = 0x12
	mgmtStatusPermissionDenied = 0x14

	mgmtSettingPowered      uint32 = 1 << 0
	mgmtSettingConnectable  uint32 = 1 << 1
	mgmtSettingDiscoverable uint32 = 1 << 3
	mgmtSettingBondable     uint32 = 1 << 4
	mgmtSettingSSP          uint32 = 1 << 6
	mgmtSettingBREDR        uint32 = 1 << 7
	mgmtSettingLE           uint32 = 1 << 9
	mgmtSettingAdvertising  uint32 = 1 << 10
	mgmtSettingSecureConn   uint32 = 1 << 11

	mgmtOpReadVersion        = 0x0001
	mgmtOpReadCommands       = 0x0002
	mgmtOpReadIndexList      = 0x0003
	mgmtOpReadInfo           = 0x0004
	mgmtOpSetPowered         = 0x0005
	mgmtOpSetDiscoverable    = 0x0006
	mgmtOpSetConnectable     = 0x0007
	mgmtOpSetFastConnectable = 0x0008
	mgmtOpSetBondable        = 0x0009
	mgmtOpSetLinkSecurity    = 0x000A
	mgmtOpSetSSP             = 0x000B
	mgmtOpSetHS              = 0x000C
	mgmtOpSetLE              = 0x000D
	mgmtOpSetDevClass        = 0x000E
	mgmtOpSetLocalName       = 0x000F
	mgmtOpAddUUID            = 0x0010
	mgmtOpRemoveUUID         = 0x0011
	mgmtOpLoadLinkKeys       = 0x0012
	mgmtOpLoadLongTermKeys   = 0x0013
	mgmtOpDisconnect         = 0x0014
	mgmtOpGetConnections     = 0x0015
	mgmtOpSetIOCapability    = 0x0018
	mgmtOpPairDevice         = 0x0019
	mgmtOpCancelPairDevice   = 0x001A
	mgmtOpUnpairDevice       = 0x001B
	mgmtOpStartDiscovery     = 0x0023
	mgmtOpStopDiscovery      = 0x0024
	mgmtOpConfirmName        = 0x0025
	mgmtOpSetDeviceID        = 0x0028
	mgmtOpSetAdvertising     = 0x0029
	mgmtOpSetBREDR           = 0x002A
	mgmtOpSetScanParams      = 0x002C
	mgmtOpSetSecureConn      = 0x002D
	mgmtOpSetPrivacy         = 0x002F
	mgmtOpLoadIRKs           = 0x0030
	mgmtOpAddDevice          = 0x0033
	mgmtOpRemoveDevice       = 0x0034
	mgmtOpLoadConnParam      = 0x0035
	mgmtOpReadUnconfIdxList  = 0x0036
	mgmtOpStartSvcDiscovery  = 0x003A
	mgmtOpReadExtIndexList   = 0x003C
	mgmtOpReadAdvFeatures    = 0x003D
	mgmtOpAddAdvertising     = 0x003E
	mgmtOpRemoveAdvertising  = 0x003F
	mgmtOpGetAdvSizeInfo     = 0x0040
	mgmtOpStartLimDiscovery  = 0x0041
	mgmtOpReadExtInfo        = 0x0042
	mgmtOpSetAppearance      = 0x0043
	mgmtOpSetBlockedKeys     = 0x0046
	mgmtOpReadExpFeatures    = 0x0049
	mgmtOpReadDefSysConfig   = 0x004B
	mgmtOpReadDefRunConfig   = 0x004D

	mgmtEvCmdComplete        = 0x0001
	mgmtEvCmdStatus          = 0x0002
	mgmtEvNewSettings        = 0x0006
	mgmtEvClassOfDevChanged  = 0x0007
	mgmtEvLocalNameChanged   = 0x0008
	mgmtEvDeviceConnected    = 0x000B
	mgmtEvDeviceDisconnected = 0x000C
	mgmtEvDeviceFound        = 0x0012
	mgmtEvDiscovering        = 0x0013
	mgmtEvDeviceUnpaired     = 0x0016
	mgmtEvAdvertisingAdded   = 0x0023
	mgmtEvAdvertisingRemoved = 0x0024

	mgmtDevFoundNotConnectable uint32 = 1 << 2
	mgmtDevDisconnRemote       uint8  = 0x03

	mgmtAdvFlagConnectable uint32 = 1 << 0
	mgmtAdvFlagDiscov      uint32 = 1 << 1
	mgmtAdvFlagLimited     uint32 = 1 << 2
	mgmtAdvFlagFlags       uint32 = 1 << 3
	mgmtAdvFlagTxPower     uint32 = 1 << 4
	mgmtAdvFlagAppearance  uint32 = 1 << 5
	mgmtAdvFlagLocalName   uint32 = 1 << 6
	mgmtMaxAdvInstances    uint8  = 4
)

var supportedMGMTCommands = []uint16{
	mgmtOpReadVersion,
	mgmtOpReadCommands,
	mgmtOpReadIndexList,
	mgmtOpReadInfo,
	mgmtOpSetPowered,
	mgmtOpSetDiscoverable,
	mgmtOpSetConnectable,
	mgmtOpSetFastConnectable,
	mgmtOpSetBondable,
	mgmtOpSetLinkSecurity,
	mgmtOpSetSSP,
	mgmtOpSetHS,
	mgmtOpSetLE,
	mgmtOpSetDevClass,
	mgmtOpSetLocalName,
	mgmtOpAddUUID,
	mgmtOpRemoveUUID,
	mgmtOpLoadLinkKeys,
	mgmtOpLoadLongTermKeys,
	mgmtOpDisconnect,
	mgmtOpGetConnections,
	mgmtOpSetIOCapability,
	mgmtOpPairDevice,
	mgmtOpCancelPairDevice,
	mgmtOpUnpairDevice,
	mgmtOpStartDiscovery,
	mgmtOpStopDiscovery,
	mgmtOpConfirmName,
	mgmtOpSetDeviceID,
	mgmtOpSetAdvertising,
	mgmtOpSetBREDR,
	mgmtOpSetScanParams,
	mgmtOpSetSecureConn,
	mgmtOpSetPrivacy,
	mgmtOpLoadIRKs,
	mgmtOpAddDevice,
	mgmtOpRemoveDevice,
	mgmtOpLoadConnParam,
	mgmtOpReadUnconfIdxList,
	mgmtOpStartSvcDiscovery,
	mgmtOpReadExtIndexList,
	mgmtOpReadAdvFeatures,
	mgmtOpAddAdvertising,
	mgmtOpRemoveAdvertising,
	mgmtOpGetAdvSizeInfo,
	mgmtOpStartLimDiscovery,
	mgmtOpReadExtInfo,
	mgmtOpSetAppearance,
	mgmtOpSetBlockedKeys,
	mgmtOpReadExpFeatures,
	mgmtOpReadDefSysConfig,
	mgmtOpReadDefRunConfig,
}

var supportedMGMTEvents = []uint16{
	mgmtEvCmdComplete,
	mgmtEvCmdStatus,
	mgmtEvNewSettings,
	mgmtEvClassOfDevChanged,
	mgmtEvLocalNameChanged,
	mgmtEvDeviceConnected,
	mgmtEvDeviceDisconnected,
	mgmtEvDeviceFound,
	mgmtEvDiscovering,
	mgmtEvDeviceUnpaired,
	mgmtEvAdvertisingAdded,
	mgmtEvAdvertisingRemoved,
}

func encodeMGMTEvent(eventCode, index uint16, payload []byte) []byte {
	out := make([]byte, mgmtHeaderSize+len(payload))
	binary.LittleEndian.PutUint16(out[0:2], eventCode)
	binary.LittleEndian.PutUint16(out[2:4], index)
	binary.LittleEndian.PutUint16(out[4:6], uint16(len(payload)))
	copy(out[mgmtHeaderSize:], payload)
	return out
}

func encodeMGMTComplete(opcode, index uint16, data []byte) []byte {
	payload := make([]byte, 3+len(data))
	binary.LittleEndian.PutUint16(payload[0:2], opcode)
	payload[2] = mgmtStatusSuccess
	copy(payload[3:], data)
	return encodeMGMTEvent(mgmtEvCmdComplete, index, payload)
}

func encodeMGMTStatus(opcode, index uint16, status uint8) []byte {
	var payload [3]byte
	binary.LittleEndian.PutUint16(payload[0:2], opcode)
	payload[2] = status
	return encodeMGMTEvent(mgmtEvCmdStatus, index, payload[:])
}

func encodeUint32LE(v uint32) []byte {
	var b [4]byte
	binary.LittleEndian.PutUint32(b[:], v)
	return b[:]
}

func encodeMGMTAddr(bdaddr [6]byte, addrType uint8) []byte {
	var out [mgmtAddrInfoSize]byte
	copy(out[0:6], bdaddr[:])
	out[6] = addrType
	return out[:]
}

func encodeDiscoveringEvent(mask uint8, discovering bool) []byte {
	var state uint8
	if discovering {
		state = 1
	}
	return []byte{mask, state}
}

func encodeDeviceFoundEvent(bdaddr [6]byte, addrType uint8, rssi int8, flags uint32, eir []byte) []byte {
	out := make([]byte, mgmtAddrInfoSize+1+4+2+len(eir))
	copy(out[0:6], bdaddr[:])
	out[6] = addrType
	out[7] = byte(rssi)
	binary.LittleEndian.PutUint32(out[8:12], flags)
	binary.LittleEndian.PutUint16(out[12:14], uint16(len(eir)))
	copy(out[14:], eir)
	return out
}

func encodeDeviceConnectedEvent(bdaddr [6]byte, addrType uint8) []byte {
	var out [mgmtAddrInfoSize + 4 + 2]byte
	copy(out[0:6], bdaddr[:])
	out[6] = addrType
	return out[:]
}

func encodeDeviceDisconnectedEvent(bdaddr [6]byte, addrType uint8) []byte {
	var out [mgmtAddrInfoSize + 1]byte
	copy(out[0:6], bdaddr[:])
	out[6] = addrType
	out[7] = mgmtDevDisconnRemote
	return out[:]
}

func encodeCompleteNameEIR(name string) []byte {
	if name == "" {
		return nil
	}
	if len(name) > 240 {
		name = name[:240]
	}
	out := make([]byte, 2+len(name))
	out[0] = byte(1 + len(name))
	out[1] = 0x09 // Complete Local Name AD type
	copy(out[2:], name)
	return out
}

func copyFixedCString(dst []byte, s string) {
	if len(dst) == 0 {
		return
	}
	if len(s) >= len(dst) {
		s = s[:len(dst)-1]
	}
	copy(dst, s)
}

func trimCString(b []byte) string {
	for i, c := range b {
		if c == 0 {
			return strings.TrimSpace(string(b[:i]))
		}
	}
	return strings.TrimSpace(string(b))
}
