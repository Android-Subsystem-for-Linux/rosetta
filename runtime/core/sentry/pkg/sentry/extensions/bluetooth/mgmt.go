//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"strings"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"gvisor.dev/gvisor/pkg/abi/linux"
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

func (s *Stack) handleMGMTCommand(raw []byte) []byte {
	if len(raw) < mgmtHeaderSize {
		return nil
	}
	opcode := binary.LittleEndian.Uint16(raw[0:2])
	index := binary.LittleEndian.Uint16(raw[2:4])
	plen := binary.LittleEndian.Uint16(raw[4:6])
	if len(raw) < mgmtHeaderSize+int(plen) {
		return encodeMGMTStatus(opcode, index, mgmtStatusInvalidParams)
	}
	params := raw[mgmtHeaderSize : mgmtHeaderSize+int(plen)]

	switch opcode {
	case mgmtOpReadVersion:
		return s.mgmtReadVersion(index)
	case mgmtOpReadCommands:
		return s.mgmtReadCommands(index)
	case mgmtOpReadIndexList:
		return s.mgmtReadIndexList(index)
	case mgmtOpReadUnconfIdxList:
		return encodeMGMTComplete(opcode, linux.HCI_DEV_NONE, make([]byte, 2))
	case mgmtOpReadExtIndexList:
		return s.mgmtReadExtIndexList(index)
	case mgmtOpReadExpFeatures:
		return encodeMGMTComplete(opcode, index, make([]byte, 2))
	case mgmtOpReadDefSysConfig, mgmtOpReadDefRunConfig:
		return encodeMGMTComplete(opcode, index, nil)
	}

	if index != 0 {
		return encodeMGMTStatus(opcode, index, mgmtStatusInvalidIndex)
	}
	return s.dispatchControllerMGMT(opcode, params)
}

func (s *Stack) dispatchControllerMGMT(opcode uint16, params []byte) []byte {
	switch opcode {
	case mgmtOpReadInfo:
		return s.mgmtReadInfo()
	case mgmtOpReadExtInfo:
		return s.mgmtReadExtInfo()
	case mgmtOpSetPowered:
		return s.mgmtSetPowered(params)
	case mgmtOpSetDiscoverable, mgmtOpSetConnectable, mgmtOpSetFastConnectable,
		mgmtOpSetBondable, mgmtOpSetLinkSecurity, mgmtOpSetSSP, mgmtOpSetHS,
		mgmtOpSetLE, mgmtOpSetBREDR, mgmtOpSetSecureConn, mgmtOpSetPrivacy,
		mgmtOpSetAdvertising:
		return s.mgmtAckCurrentSettings(opcode)
	case mgmtOpSetDevClass:
		return s.mgmtSetDevClass(params)
	case mgmtOpSetLocalName:
		return s.mgmtSetLocalName(params)
	case mgmtOpAddUUID, mgmtOpRemoveUUID:
		return s.mgmtUpdateUUID(opcode, params)
	case mgmtOpSetAppearance:
		return s.mgmtSetAppearance(params)
	case mgmtOpLoadLinkKeys, mgmtOpLoadLongTermKeys, mgmtOpLoadIRKs,
		mgmtOpLoadConnParam, mgmtOpSetIOCapability, mgmtOpSetDeviceID,
		mgmtOpSetScanParams, mgmtOpSetBlockedKeys:
		return encodeMGMTComplete(opcode, 0, nil)
	case mgmtOpAddDevice, mgmtOpRemoveDevice:
		return s.mgmtEchoAddr(opcode, params)
	case mgmtOpConfirmName:
		return s.mgmtEchoAddr(opcode, params)
	case mgmtOpGetConnections:
		return s.mgmtGetConnections()
	case mgmtOpDisconnect:
		return s.mgmtDisconnect(params)
	case mgmtOpPairDevice:
		return s.mgmtPairDevice(params)
	case mgmtOpCancelPairDevice:
		return s.mgmtEchoAddr(opcode, params)
	case mgmtOpUnpairDevice:
		return encodeMGMTStatus(opcode, 0, mgmtStatusNotSupported)
	case mgmtOpStartDiscovery, mgmtOpStartSvcDiscovery, mgmtOpStartLimDiscovery:
		return s.mgmtStartDiscovery(opcode, params)
	case mgmtOpStopDiscovery:
		return s.mgmtStopDiscovery(params)
	case mgmtOpReadAdvFeatures:
		return s.mgmtReadAdvFeatures()
	case mgmtOpGetAdvSizeInfo:
		return s.mgmtGetAdvSizeInfo(params)
	case mgmtOpAddAdvertising:
		return s.mgmtAddAdvertising(params)
	case mgmtOpRemoveAdvertising:
		return s.mgmtRemoveAdvertising(params)
	default:
		return encodeMGMTStatus(opcode, 0, mgmtStatusUnknownCommand)
	}
}

func (*Stack) mgmtReadVersion(index uint16) []byte {
	if index != linux.HCI_DEV_NONE {
		return encodeMGMTStatus(mgmtOpReadVersion, index, mgmtStatusInvalidIndex)
	}
	var out [3]byte
	out[0] = mgmtVersion
	binary.LittleEndian.PutUint16(out[1:3], mgmtRevision)
	return encodeMGMTComplete(mgmtOpReadVersion, linux.HCI_DEV_NONE, out[:])
}

func (*Stack) mgmtReadCommands(index uint16) []byte {
	if index != linux.HCI_DEV_NONE {
		return encodeMGMTStatus(mgmtOpReadCommands, index, mgmtStatusInvalidIndex)
	}
	out := make([]byte, 4+2*len(supportedMGMTCommands)+2*len(supportedMGMTEvents))
	binary.LittleEndian.PutUint16(out[0:2], uint16(len(supportedMGMTCommands)))
	binary.LittleEndian.PutUint16(out[2:4], uint16(len(supportedMGMTEvents)))
	off := 4
	for _, cmd := range supportedMGMTCommands {
		binary.LittleEndian.PutUint16(out[off:off+2], cmd)
		off += 2
	}
	for _, ev := range supportedMGMTEvents {
		binary.LittleEndian.PutUint16(out[off:off+2], ev)
		off += 2
	}
	return encodeMGMTComplete(mgmtOpReadCommands, linux.HCI_DEV_NONE, out)
}

func (*Stack) mgmtReadIndexList(index uint16) []byte {
	if index != linux.HCI_DEV_NONE {
		return encodeMGMTStatus(mgmtOpReadIndexList, index, mgmtStatusInvalidIndex)
	}
	var out [4]byte
	binary.LittleEndian.PutUint16(out[0:2], 1)
	binary.LittleEndian.PutUint16(out[2:4], 0)
	return encodeMGMTComplete(mgmtOpReadIndexList, linux.HCI_DEV_NONE, out[:])
}

func (*Stack) mgmtReadExtIndexList(index uint16) []byte {
	if index != linux.HCI_DEV_NONE {
		return encodeMGMTStatus(mgmtOpReadExtIndexList, index, mgmtStatusInvalidIndex)
	}
	var out [6]byte
	binary.LittleEndian.PutUint16(out[0:2], 1)
	binary.LittleEndian.PutUint16(out[2:4], 0) // index 0
	out[4] = 0x00                              // Primary BR/EDR + LE controller
	out[5] = hciBusVirtual
	return encodeMGMTComplete(mgmtOpReadExtIndexList, linux.HCI_DEV_NONE, out[:])
}

func (s *Stack) mgmtReadInfo() []byte {
	s.refreshAdapter()
	addr := s.controllerBDAddr()

	s.mu.Lock()
	supported := s.supportedSettingsLocked()
	current := s.currentSettingsLocked()
	devClass := s.devClass
	name := s.localName
	shortName := s.localShortName
	s.mu.Unlock()

	out := make([]byte, 6+1+2+4+4+3+mgmtMaxNameLen+mgmtMaxShortNameLen)
	copy(out[0:6], addr[:])
	out[6] = mgmtBTVersion52
	binary.LittleEndian.PutUint16(out[7:9], mgmtManufacturerCode)
	binary.LittleEndian.PutUint32(out[9:13], supported)
	binary.LittleEndian.PutUint32(out[13:17], current)
	copy(out[17:20], devClass[:])
	copyFixedCString(out[20:20+mgmtMaxNameLen], name)
	copyFixedCString(out[20+mgmtMaxNameLen:], shortName)
	return encodeMGMTComplete(mgmtOpReadInfo, 0, out)
}

func (s *Stack) mgmtReadExtInfo() []byte {
	s.refreshAdapter()
	addr := s.controllerBDAddr()

	s.mu.Lock()
	supported := s.supportedSettingsLocked()
	current := s.currentSettingsLocked()
	name := s.localName
	s.mu.Unlock()

	eir := encodeCompleteNameEIR(name)
	out := make([]byte, 6+1+2+4+4+2+len(eir))
	copy(out[0:6], addr[:])
	out[6] = mgmtBTVersion52
	binary.LittleEndian.PutUint16(out[7:9], mgmtManufacturerCode)
	binary.LittleEndian.PutUint32(out[9:13], supported)
	binary.LittleEndian.PutUint32(out[13:17], current)
	binary.LittleEndian.PutUint16(out[17:19], uint16(len(eir)))
	copy(out[19:], eir)
	return encodeMGMTComplete(mgmtOpReadExtInfo, 0, out)
}

func (s *Stack) mgmtSetPowered(params []byte) []byte {
	if len(params) < 1 {
		return encodeMGMTStatus(mgmtOpSetPowered, 0, mgmtStatusInvalidParams)
	}
	wantOn := params[0] != 0
	info := s.refreshAdapter()
	s.mu.Lock()
	current := s.currentSettingsLocked()
	s.mu.Unlock()

	hostOn := info != nil && info.GetPowered() && info.GetPermissionGranted()
	if wantOn && !hostOn {
		if info != nil && !info.GetPermissionGranted() {
			return encodeMGMTStatus(mgmtOpSetPowered, 0, mgmtStatusPermissionDenied)
		}
		// Android 13+ public API forbids silent BluetoothAdapter.enable().
		return encodeMGMTStatus(mgmtOpSetPowered, 0, mgmtStatusRFKilled)
	}
	if !wantOn && hostOn {
		return encodeMGMTStatus(mgmtOpSetPowered, 0, mgmtStatusRejected)
	}
	return encodeMGMTComplete(mgmtOpSetPowered, 0, encodeUint32LE(current))
}

func (s *Stack) mgmtAckCurrentSettings(opcode uint16) []byte {
	s.mu.Lock()
	current := s.currentSettingsLocked()
	s.mu.Unlock()
	return encodeMGMTComplete(opcode, 0, encodeUint32LE(current))
}

func (s *Stack) mgmtSetDevClass(params []byte) []byte {
	if len(params) < 2 {
		return encodeMGMTStatus(mgmtOpSetDevClass, 0, mgmtStatusInvalidParams)
	}
	s.mu.Lock()
	s.devClass = [3]byte{params[1], params[0], 0}
	devClass := s.devClass
	s.mu.Unlock()
	return encodeMGMTComplete(mgmtOpSetDevClass, 0, devClass[:])
}

func (s *Stack) mgmtSetLocalName(params []byte) []byte {
	if len(params) < mgmtMaxNameLen+mgmtMaxShortNameLen {
		return encodeMGMTStatus(mgmtOpSetLocalName, 0, mgmtStatusInvalidParams)
	}
	name := trimCString(params[:mgmtMaxNameLen])
	shortName := trimCString(params[mgmtMaxNameLen : mgmtMaxNameLen+mgmtMaxShortNameLen])
	s.mu.Lock()
	if name != "" {
		s.localName = name
	}
	if shortName != "" {
		s.localShortName = shortName
	}
	s.mu.Unlock()
	return encodeMGMTComplete(mgmtOpSetLocalName, 0, params[:mgmtMaxNameLen+mgmtMaxShortNameLen])
}

func (s *Stack) mgmtUpdateUUID(opcode uint16, params []byte) []byte {
	if len(params) < 16 {
		return encodeMGMTStatus(opcode, 0, mgmtStatusInvalidParams)
	}
	var u [16]byte
	copy(u[:], params[:16])
	s.mu.Lock()
	if opcode == mgmtOpAddUUID {
		var hint uint8
		if len(params) >= 17 {
			hint = params[16]
		}
		s.uuids[u] = hint
	} else {
		delete(s.uuids, u)
	}
	devClass := s.devClass
	s.mu.Unlock()
	return encodeMGMTComplete(opcode, 0, devClass[:])
}

func (s *Stack) mgmtSetAppearance(params []byte) []byte {
	if len(params) < 2 {
		return encodeMGMTStatus(mgmtOpSetAppearance, 0, mgmtStatusInvalidParams)
	}
	s.mu.Lock()
	s.appearance = binary.LittleEndian.Uint16(params[:2])
	s.mu.Unlock()
	return encodeMGMTComplete(mgmtOpSetAppearance, 0, nil)
}

func (*Stack) mgmtEchoAddr(opcode uint16, params []byte) []byte {
	if len(params) < mgmtAddrInfoSize {
		return encodeMGMTStatus(opcode, 0, mgmtStatusInvalidParams)
	}
	return encodeMGMTComplete(opcode, 0, params[:mgmtAddrInfoSize])
}

func (s *Stack) mgmtGetConnections() []byte {
	s.mu.Lock()
	out := make([]byte, 2+mgmtAddrInfoSize*len(s.activeConns))
	binary.LittleEndian.PutUint16(out[0:2], uint16(len(s.activeConns)))
	off := 2
	for _, sa := range s.activeConns {
		copy(out[off:off+6], sa.BDAddr[:])
		out[off+6] = sa.BDAddrType
		off += mgmtAddrInfoSize
	}
	s.mu.Unlock()
	return encodeMGMTComplete(mgmtOpGetConnections, 0, out)
}

func (s *Stack) mgmtDisconnect(params []byte) []byte {
	if len(params) < mgmtAddrInfoSize {
		return encodeMGMTStatus(mgmtOpDisconnect, 0, mgmtStatusInvalidParams)
	}
	var bdaddr [6]byte
	copy(bdaddr[:], params[:6])
	addr := strings.ToUpper(formatBDAddr(bdaddr))

	s.mu.Lock()
	var toClose []*attServerBridge
	for id, g := range s.gattSessions {
		if strings.EqualFold(g.peerAddr, addr) {
			toClose = append(toClose, g)
			delete(s.gattSessions, id)
		}
	}
	s.mu.Unlock()
	for _, g := range toClose {
		g.close()
	}
	return encodeMGMTComplete(mgmtOpDisconnect, 0, params[:mgmtAddrInfoSize])
}

func (s *Stack) mgmtPairDevice(params []byte) []byte {
	if len(params) < mgmtAddrInfoSize {
		return encodeMGMTStatus(mgmtOpPairDevice, 0, mgmtStatusInvalidParams)
	}
	var bdaddr [6]byte
	copy(bdaddr[:], params[:6])
	addrType := params[6]
	ctx, cancel := s.rpcContext()
	defer cancel()
	_, err := s.client.CreateBond(ctx, &bluetoothpb.PeerRequest{
		SessionId: s.sessionID,
		Peer: &bluetoothpb.PeerAddress{
			Address:     formatBDAddr(bdaddr),
			AddressType: addrTypeToProto(addrType),
		},
	})
	if err != nil {
		return encodeMGMTStatus(mgmtOpPairDevice, 0, mgmtStatusFailed)
	}
	return encodeMGMTComplete(mgmtOpPairDevice, 0, params[:mgmtAddrInfoSize])
}

func (s *Stack) mgmtStartDiscovery(opcode uint16, params []byte) []byte {
	if len(params) < 1 {
		return encodeMGMTStatus(opcode, 0, mgmtStatusInvalidParams)
	}
	mask := params[0]
	ctx, cancel := s.rpcContext()
	defer cancel()
	if _, err := s.client.SetDiscovery(ctx, &bluetoothpb.DiscoveryRequest{
		SessionId:     s.sessionID,
		Enabled:       true,
		TransportMask: uint32(mask),
	}); err != nil {
		return encodeMGMTStatus(opcode, 0, mgmtStatusNotPowered)
	}
	s.mu.Lock()
	s.discovering = true
	s.discoveryMask = uint32(mask)
	s.mu.Unlock()
	s.broadcastMGMTEvent(mgmtEvDiscovering, encodeDiscoveringEvent(mask, true))
	return encodeMGMTComplete(opcode, 0, []byte{mask})
}

func (s *Stack) mgmtStopDiscovery(params []byte) []byte {
	if len(params) < 1 {
		return encodeMGMTStatus(mgmtOpStopDiscovery, 0, mgmtStatusInvalidParams)
	}
	mask := params[0]
	ctx, cancel := s.rpcContext()
	defer cancel()
	_, _ = s.client.SetDiscovery(ctx, &bluetoothpb.DiscoveryRequest{
		SessionId:     s.sessionID,
		Enabled:       false,
		TransportMask: uint32(mask),
	})
	s.mu.Lock()
	s.discovering = false
	s.mu.Unlock()
	s.broadcastMGMTEvent(mgmtEvDiscovering, encodeDiscoveringEvent(mask, false))
	return encodeMGMTComplete(mgmtOpStopDiscovery, 0, []byte{mask})
}

func (s *Stack) mgmtReadAdvFeatures() []byte {
	s.mu.Lock()
	instances := make([]byte, 0, len(s.advInstances))
	for inst := range s.advInstances {
		instances = append(instances, inst)
	}
	s.mu.Unlock()

	supported := mgmtAdvFlagConnectable | mgmtAdvFlagDiscov | mgmtAdvFlagLimited |
		mgmtAdvFlagFlags | mgmtAdvFlagTxPower | mgmtAdvFlagAppearance | mgmtAdvFlagLocalName
	out := make([]byte, 8+len(instances))
	binary.LittleEndian.PutUint32(out[0:4], supported)
	out[4] = 31 // max_adv_data_len
	out[5] = 31 // max_scan_rsp_len
	out[6] = mgmtMaxAdvInstances
	out[7] = uint8(len(instances))
	copy(out[8:], instances)
	return encodeMGMTComplete(mgmtOpReadAdvFeatures, 0, out)
}

func (*Stack) mgmtGetAdvSizeInfo(params []byte) []byte {
	if len(params) < 5 {
		return encodeMGMTStatus(mgmtOpGetAdvSizeInfo, 0, mgmtStatusInvalidParams)
	}
	var out [7]byte
	out[0] = params[0]
	copy(out[1:5], params[1:5])
	out[5] = 31
	out[6] = 31
	return encodeMGMTComplete(mgmtOpGetAdvSizeInfo, 0, out[:])
}

func (s *Stack) mgmtAddAdvertising(params []byte) []byte {
	if len(params) < 11 {
		return encodeMGMTStatus(mgmtOpAddAdvertising, 0, mgmtStatusInvalidParams)
	}
	instance := params[0]
	flags := binary.LittleEndian.Uint32(params[1:5])
	timeout := binary.LittleEndian.Uint16(params[7:9])
	advLen := int(params[9])
	scanRspLen := int(params[10])
	if instance == 0 || instance > mgmtMaxAdvInstances || len(params) < 11+advLen+scanRspLen {
		return encodeMGMTStatus(mgmtOpAddAdvertising, 0, mgmtStatusInvalidParams)
	}
	advData := append([]byte(nil), params[11:11+advLen]...)
	scanRspData := append([]byte(nil), params[11+advLen:11+advLen+scanRspLen]...)

	// Sync local bluetoothd GATT server database before advertising begins.
	s.ensureGattServerBridge()

	req := &bluetoothpb.AdvertisingRequest{
		SessionId:      s.sessionID,
		Instance:       uint32(instance),
		Enabled:        true,
		Connectable:    flags&mgmtAdvFlagConnectable != 0,
		Scannable:      scanRspLen > 0 || flags&mgmtAdvFlagConnectable != 0,
		AdvData:        advData,
		ScanRspData:    scanRspData,
		TimeoutSeconds: uint32(timeout),
	}
	ctx, cancel := s.rpcContext()
	defer cancel()
	if _, err := s.client.SetAdvertising(ctx, req); err != nil {
		return encodeMGMTStatus(mgmtOpAddAdvertising, 0, mgmtStatusFailed)
	}
	s.mu.Lock()
	s.advInstances[instance] = req
	settings := s.currentSettingsLocked()
	s.mu.Unlock()

	s.broadcastMGMTEvent(mgmtEvAdvertisingAdded, []byte{instance})
	s.broadcastMGMTEvent(mgmtEvNewSettings, encodeUint32LE(settings))
	return encodeMGMTComplete(mgmtOpAddAdvertising, 0, []byte{instance})
}

func (s *Stack) mgmtRemoveAdvertising(params []byte) []byte {
	if len(params) < 1 {
		return encodeMGMTStatus(mgmtOpRemoveAdvertising, 0, mgmtStatusInvalidParams)
	}
	instance := params[0]
	ctx, cancel := s.rpcContext()
	defer cancel()
	_, _ = s.client.SetAdvertising(ctx, &bluetoothpb.AdvertisingRequest{
		SessionId: s.sessionID,
		Instance:  uint32(instance),
		Enabled:   false,
	})
	s.mu.Lock()
	if instance == 0 {
		clear(s.advInstances)
	} else {
		delete(s.advInstances, instance)
	}
	settings := s.currentSettingsLocked()
	s.mu.Unlock()

	s.broadcastMGMTEvent(mgmtEvAdvertisingRemoved, []byte{instance})
	s.broadcastMGMTEvent(mgmtEvNewSettings, encodeUint32LE(settings))
	return encodeMGMTComplete(mgmtOpRemoveAdvertising, 0, []byte{instance})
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
