//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"strings"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"gvisor.dev/gvisor/pkg/abi/linux"
)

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
	case mgmtOpAddDevice, mgmtOpRemoveDevice, mgmtOpConfirmName, mgmtOpCancelPairDevice:
		return s.mgmtEchoAddr(opcode, params)
	case mgmtOpGetConnections:
		return s.mgmtGetConnections()
	case mgmtOpDisconnect:
		return s.mgmtDisconnect(params)
	case mgmtOpPairDevice:
		return s.mgmtPairDevice(params)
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
