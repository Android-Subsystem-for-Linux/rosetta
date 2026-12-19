//go:build linux || android

package bluetooth

import (
	"bytes"
	stdctx "context"
	"encoding/binary"
	"net"
	"path/filepath"
	"sync"
	"testing"
	"time"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"github.com/go-ble/ble"
	"github.com/go-ble/ble/linux/att"
	"google.golang.org/grpc"
	"google.golang.org/protobuf/types/known/emptypb"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
)

type mockBluetoothHost struct {
	bluetoothpb.UnimplementedBluetoothHostServer

	mu            sync.Mutex
	adapter       *bluetoothpb.AdapterInfo
	discoveryOn   bool
	discoveryMask uint32
	advEnabled    bool
	advData       []byte
	syncedDB      *bluetoothpb.GattDatabase
	gattValues    map[uint16][]byte
	writeLog      []string
	notifyState   map[uint16]uint16
	readErrCode   map[uint16]uint32
	uuidsByPeer   map[string][]string
	negotiatedMTU uint32
}

func newMockBluetoothHost() *mockBluetoothHost {
	return &mockBluetoothHost{
		adapter: &bluetoothpb.AdapterInfo{
			Address:               "11:22:33:44:55:66",
			Name:                  "Pixel Test BT",
			Available:             true,
			Powered:               true,
			PermissionGranted:     true,
			LeSupported:           true,
			LePeripheralSupported: true,
		},
		gattValues: map[uint16][]byte{
			0x0003: []byte("0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ"),
		},
		notifyState:   make(map[uint16]uint16),
		readErrCode:   map[uint16]uint32{0x0006: uint32(ble.ErrAuthorization)},
		uuidsByPeer:   map[string][]string{"AA:BB:CC:DD:EE:FF": {sppUUID}},
		negotiatedMTU: 247,
	}
}

func (m *mockBluetoothHost) Session(stream bluetoothpb.BluetoothHost_SessionServer) error {
	if _, err := stream.Recv(); err != nil {
		return err
	}
	m.mu.Lock()
	info := m.adapter
	m.mu.Unlock()
	_ = stream.Send(&bluetoothpb.HostEvent{
		Kind: &bluetoothpb.HostEvent_AdapterChanged{AdapterChanged: info},
	})
	<-stream.Context().Done()
	return stream.Context().Err()
}

func (m *mockBluetoothHost) GetAdapterInfo(stdctx.Context, *bluetoothpb.SessionRef) (*bluetoothpb.AdapterInfo, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.adapter, nil
}

func (m *mockBluetoothHost) SetDiscovery(_ stdctx.Context, req *bluetoothpb.DiscoveryRequest) (*emptypb.Empty, error) {
	m.mu.Lock()
	m.discoveryOn = req.GetEnabled()
	m.discoveryMask = req.GetTransportMask()
	m.mu.Unlock()
	return &emptypb.Empty{}, nil
}

func (m *mockBluetoothHost) FetchUuids(_ stdctx.Context, req *bluetoothpb.PeerRequest) (*bluetoothpb.UuidList, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	return &bluetoothpb.UuidList{Uuids: m.uuidsByPeer[req.GetPeer().GetAddress()]}, nil
}

func (m *mockBluetoothHost) GattRequestMtu(_ stdctx.Context, req *bluetoothpb.GattMtuRequest) (*bluetoothpb.GattMtuResponse, error) {
	m.mu.Lock()
	mtu := min(req.GetMtu(), m.negotiatedMTU)
	m.mu.Unlock()
	return &bluetoothpb.GattMtuResponse{Mtu: mtu, AttStatus: uint32(ble.ErrSuccess)}, nil
}

func (m *mockBluetoothHost) GattRead(_ stdctx.Context, req *bluetoothpb.GattReadRequest) (*bluetoothpb.GattReadResponse, error) {
	m.mu.Lock()
	defer m.mu.Unlock()
	h := uint16(req.GetHandle())
	if code, blocked := m.readErrCode[h]; blocked {
		return &bluetoothpb.GattReadResponse{AttStatus: code}, nil
	}
	return &bluetoothpb.GattReadResponse{Value: m.gattValues[h], AttStatus: uint32(ble.ErrSuccess)}, nil
}

func (m *mockBluetoothHost) GattWrite(_ stdctx.Context, req *bluetoothpb.GattWriteRequest) (*bluetoothpb.GattStatusResponse, error) {
	m.mu.Lock()
	m.gattValues[uint16(req.GetHandle())] = append([]byte(nil), req.GetValue()...)
	if req.GetWithoutResponse() {
		m.writeLog = append(m.writeLog, string(req.GetValue()))
	}
	m.mu.Unlock()
	return &bluetoothpb.GattStatusResponse{AttStatus: uint32(ble.ErrSuccess)}, nil
}

func (m *mockBluetoothHost) GattSetNotify(_ stdctx.Context, req *bluetoothpb.GattNotifyRequest) (*bluetoothpb.GattStatusResponse, error) {
	var bits uint16
	if req.GetNotify() {
		bits |= 0x0001
	}
	if req.GetIndicate() {
		bits |= 0x0002
	}
	m.mu.Lock()
	m.notifyState[uint16(req.GetValueHandle())] = bits
	m.mu.Unlock()
	return &bluetoothpb.GattStatusResponse{AttStatus: uint32(ble.ErrSuccess)}, nil
}

func (m *mockBluetoothHost) SetAdvertising(_ stdctx.Context, req *bluetoothpb.AdvertisingRequest) (*emptypb.Empty, error) {
	m.mu.Lock()
	m.advEnabled = req.GetEnabled()
	m.advData = append([]byte(nil), req.GetAdvData()...)
	m.mu.Unlock()
	return &emptypb.Empty{}, nil
}

func (m *mockBluetoothHost) SyncGattServer(_ stdctx.Context, req *bluetoothpb.SyncGattServerRequest) (*emptypb.Empty, error) {
	m.mu.Lock()
	m.syncedDB = req.GetDatabase()
	m.mu.Unlock()
	return &emptypb.Empty{}, nil
}

func startMockHost(t *testing.T, host *mockBluetoothHost) string {
	t.Helper()
	sockPath := filepath.Join(t.TempDir(), "bt.sock")
	lis, err := net.Listen("unix", sockPath)
	if err != nil {
		t.Fatalf("listen unix %s: %v", sockPath, err)
	}
	srv := grpc.NewServer()
	bluetoothpb.RegisterBluetoothHostServer(srv, host)
	go func() { _ = srv.Serve(lis) }()
	t.Cleanup(func() {
		srv.Stop()
		_ = lis.Close()
	})
	return sockPath
}

func buildMGMTReq(opcode, index uint16, params []byte) []byte {
	out := make([]byte, mgmtHeaderSize+len(params))
	binary.LittleEndian.PutUint16(out[0:2], opcode)
	binary.LittleEndian.PutUint16(out[2:4], index)
	binary.LittleEndian.PutUint16(out[4:6], uint16(len(params)))
	copy(out[mgmtHeaderSize:], params)
	return out
}

func TestBDAddrAndUUIDWireEncoding(t *testing.T) {
	bd, ok := parseBDAddr("AA:BB:CC:DD:EE:FF")
	if !ok {
		t.Fatal("parseBDAddr failed")
	}
	want := [6]byte{0xFF, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA}
	if bd != want {
		t.Fatalf("bdaddr wire bytes = %x, want %x", bd, want)
	}
	if got := formatBDAddr(bd); got != "AA:BB:CC:DD:EE:FF" {
		t.Fatalf("formatBDAddr = %q, want AA:BB:CC:DD:EE:FF", got)
	}

	att16, ok := uuidToATTBytes("0000180f-0000-1000-8000-00805f9b34fb")
	if !ok || len(att16) != 2 || binary.LittleEndian.Uint16(att16) != 0x180F {
		t.Fatalf("uuidToATTBytes(180F) = %x (ok=%v)", att16, ok)
	}
	roundTrip, ok := uuidFromATTBytes(att16)
	if !ok || roundTrip != "0000180f-0000-1000-8000-00805f9b34fb" {
		t.Fatalf("uuidFromATTBytes = %q (ok=%v)", roundTrip, ok)
	}

	custom := "12345678-9abc-def0-1234-56789abcdef0"
	att128, ok := uuidToATTBytes(custom)
	if !ok || len(att128) != 16 {
		t.Fatalf("uuidToATTBytes(custom) = %x (ok=%v)", att128, ok)
	}
	if got, ok := uuidFromATTBytes(att128); !ok || got != custom {
		t.Fatalf("uuidFromATTBytes(128) = %q, want %q", got, custom)
	}
}

func TestMGMTCommandsAndSysfs(t *testing.T) {
	host := newMockBluetoothHost()
	sockPath := startMockHost(t, host)
	stack, err := NewStack(nil, sockPath, nil)
	if err != nil {
		t.Fatalf("NewStack: %v", err)
	}
	defer stack.Close()

	// Verify Read Version -> 1.19.
	rsp := stack.handleMGMTCommand(buildMGMTReq(mgmtOpReadVersion, linux.HCI_DEV_NONE, nil))
	if len(rsp) != mgmtHeaderSize+6 || rsp[mgmtHeaderSize+2] != mgmtStatusSuccess {
		t.Fatalf("ReadVersion failed: %x", rsp)
	}
	if rsp[mgmtHeaderSize+3] != mgmtVersion || binary.LittleEndian.Uint16(rsp[mgmtHeaderSize+4:mgmtHeaderSize+6]) != mgmtRevision {
		t.Fatalf("unexpected version/revision: %x", rsp[mgmtHeaderSize+3:])
	}

	// Verify Read Index List -> [0].
	rsp = stack.handleMGMTCommand(buildMGMTReq(mgmtOpReadIndexList, linux.HCI_DEV_NONE, nil))
	if binary.LittleEndian.Uint16(rsp[mgmtHeaderSize+3:mgmtHeaderSize+5]) != 1 ||
		binary.LittleEndian.Uint16(rsp[mgmtHeaderSize+5:mgmtHeaderSize+7]) != 0 {
		t.Fatalf("unexpected index list: %x", rsp)
	}

	// Verify Read Info reflects mock host adapter address and powered state.
	rsp = stack.handleMGMTCommand(buildMGMTReq(mgmtOpReadInfo, 0, nil))
	if rsp[mgmtHeaderSize+2] != mgmtStatusSuccess {
		t.Fatalf("ReadInfo status = %d", rsp[mgmtHeaderSize+2])
	}
	var gotBD [6]byte
	copy(gotBD[:], rsp[mgmtHeaderSize+3:mgmtHeaderSize+9])
	if formatBDAddr(gotBD) != "11:22:33:44:55:66" {
		t.Fatalf("ReadInfo bdaddr = %s, want 11:22:33:44:55:66", formatBDAddr(gotBD))
	}
	curSettings := binary.LittleEndian.Uint32(rsp[mgmtHeaderSize+16 : mgmtHeaderSize+20])
	if curSettings&(mgmtSettingPowered|mgmtSettingLE) != (mgmtSettingPowered | mgmtSettingLE) {
		t.Fatalf("ReadInfo current_settings = %#x, want powered+LE", curSettings)
	}

	// Verify Start/Stop Discovery updates host.
	rsp = stack.handleMGMTCommand(buildMGMTReq(mgmtOpStartDiscovery, 0, []byte{0x06}))
	if rsp[mgmtHeaderSize+2] != mgmtStatusSuccess {
		t.Fatalf("StartDiscovery status = %d", rsp[mgmtHeaderSize+2])
	}
	host.mu.Lock()
	discOn, discMask := host.discoveryOn, host.discoveryMask
	host.mu.Unlock()
	if !discOn || discMask != 0x06 {
		t.Fatalf("host discovery = (%v, %#x), want (true, 0x06)", discOn, discMask)
	}

	// Verify SetPowered returns RFKILLED when host BT is powered off.
	host.mu.Lock()
	host.adapter = &bluetoothpb.AdapterInfo{
		Address:           "11:22:33:44:55:66",
		Available:         true,
		Powered:           false,
		PermissionGranted: true,
	}
	host.mu.Unlock()
	rsp = stack.handleMGMTCommand(buildMGMTReq(mgmtOpSetPowered, 0, []byte{1}))
	if rsp[mgmtHeaderSize+2] != mgmtStatusRFKilled {
		t.Fatalf("SetPowered while host off status = %#x, want RFKILLED (%#x)", rsp[mgmtHeaderSize+2], mgmtStatusRFKilled)
	}

	// Verify sysfs tree exposes /sys/class/bluetooth/hci0 and dynamic address.
	custom := &sys.CustomSysfs{}
	stack.PopulateSysfs(custom)
	hciDir := custom.Devices["virtual"].Dirs["bluetooth"].Dirs["hci0"]
	var addrBuf bytes.Buffer
	if err := hciDir.Dynamic["address"](nil, &addrBuf); err != nil {
		t.Fatalf("sysfs address generate: %v", err)
	}
	if got := addrBuf.String(); got != "11:22:33:44:55:66\n" {
		t.Fatalf("sysfs address = %q, want 11:22:33:44:55:66\\n", got)
	}
	if target := custom.Class["bluetooth"].Symlinks["hci0"]; target != "../../devices/virtual/bluetooth/hci0" {
		t.Fatalf("sysfs class symlink = %q", target)
	}
}

func TestATTServerFullLifecycle(t *testing.T) {
	host := newMockBluetoothHost()
	sockPath := startMockHost(t, host)
	stack, err := NewStack(nil, sockPath, nil)
	if err != nil {
		t.Fatalf("NewStack: %v", err)
	}
	defer stack.Close()

	db := &bluetoothpb.GattDatabase{
		Services: []*bluetoothpb.GattServiceInfo{
			{
				StartHandle: 0x0001,
				EndHandle:   0x0006,
				Uuid:        "0000180f-0000-1000-8000-00805f9b34fb",
				Primary:     true,
				Characteristics: []*bluetoothpb.GattCharacteristicInfo{
					{
						DeclarationHandle: 0x0002,
						ValueHandle:       0x0003,
						Uuid:              "00002a19-0000-1000-8000-00805f9b34fb",
						Properties:        0x1A, // Read | Write | Notify
						Descriptors: []*bluetoothpb.GattDescriptorInfo{
							{Handle: 0x0004, Uuid: "00002902-0000-1000-8000-00805f9b34fb"},
						},
					},
					{
						DeclarationHandle: 0x0005,
						ValueHandle:       0x0006,
						Uuid:              "00002a4d-0000-1000-8000-00805f9b34fb", // Protected HID report
						Properties:        0x02,
					},
				},
			},
		},
	}

	replyCh := make(chan []byte, 8)
	peerBD, _ := parseBDAddr("AA:BB:CC:DD:EE:FF")
	bridge := newATTServerBridge(stack, "conn-1", peerBD, linux.BDADDR_LE_PUBLIC, 23, db, func(p []byte) {
		replyCh <- append([]byte(nil), p...)
	}, nil)
	defer bridge.close()

	awaitReply := func() []byte {
		t.Helper()
		select {
		case rsp := <-replyCh:
			return rsp
		case <-time.After(3 * time.Second):
			t.Fatal("timed out waiting for ATT reply")
			return nil
		}
	}
	send := func(req []byte) []byte {
		t.Helper()
		bridge.handlePDU(req)
		return awaitReply()
	}

	// 1. ReadByGroupType(PrimaryService) returns only service 0x0001..0x0006 (not characteristics!).
	rsp := send([]byte{att.ReadByGroupTypeRequestCode, 0x01, 0x00, 0xFF, 0xFF, 0x00, 0x28})
	if len(rsp) != 8 || rsp[0] != att.ReadByGroupTypeResponseCode || rsp[1] != 6 ||
		binary.LittleEndian.Uint16(rsp[2:4]) != 0x0001 ||
		binary.LittleEndian.Uint16(rsp[4:6]) != 0x0006 ||
		binary.LittleEndian.Uint16(rsp[6:8]) != 0x180F {
		t.Fatalf("ReadByGroupType(Primary) = %x", rsp)
	}
	// SecondaryService must return AttrNotFound (not primary services!).
	rsp = send([]byte{att.ReadByGroupTypeRequestCode, 0x01, 0x00, 0xFF, 0xFF, 0x01, 0x28})
	if len(rsp) != 5 || rsp[0] != att.ErrorResponseCode || rsp[4] != byte(ble.ErrAttrNotFound) {
		t.Fatalf("ReadByGroupType(Secondary) = %x, want AttrNotFound", rsp)
	}

	// 2. Read + ReadBlob long value across default 23-byte MTU.
	r1 := send([]byte{att.ReadRequestCode, 0x03, 0x00})
	if len(r1) != 23 || r1[0] != att.ReadResponseCode {
		t.Fatalf("Read(0x0003) len=%d op=%#x", len(r1), r1[0])
	}
	r2 := send([]byte{att.ReadBlobRequestCode, 0x03, 0x00, 22, 0x00})
	if r2[0] != att.ReadBlobResponseCode || string(r1[1:])+string(r2[1:]) != "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGH" {
		t.Fatalf("ReadBlob combined = %q", string(r1[1:])+string(r2[1:]))
	}

	// 3. ExchangeMTU forwards to host and updates server MTU.
	rsp = send([]byte{att.ExchangeMTURequestCode, 0x00, 0x02}) // 512
	if len(rsp) != 3 || rsp[0] != att.ExchangeMTUResponseCode || binary.LittleEndian.Uint16(rsp[1:3]) != 247 {
		t.Fatalf("ExchangeMTU = %x, want 247", rsp)
	}

	// 4. Protected HID characteristic propagates ATT_ECODE_AUTHORIZATION.
	rsp = send([]byte{att.ReadRequestCode, 0x06, 0x00})
	if len(rsp) != 5 || rsp[0] != att.ErrorResponseCode || rsp[4] != byte(ble.ErrAuthorization) {
		t.Fatalf("protected read = %x, want Authorization error", rsp)
	}

	// 5. PrepareWrite + ExecuteWrite reassembles long write.
	rsp = send([]byte{att.PrepareWriteRequestCode, 0x03, 0x00, 0x00, 0x00, 'h', 'e', 'l'})
	if rsp[0] != att.PrepareWriteResponseCode {
		t.Fatalf("PrepareWrite 1 = %x", rsp)
	}
	rsp = send([]byte{att.PrepareWriteRequestCode, 0x03, 0x00, 0x03, 0x00, 'l', 'o'})
	if rsp[0] != att.PrepareWriteResponseCode {
		t.Fatalf("PrepareWrite 2 = %x", rsp)
	}
	rsp = send([]byte{att.ExecuteWriteRequestCode, 0x01})
	if len(rsp) != 1 || rsp[0] != att.ExecuteWriteResponseCode {
		t.Fatalf("ExecuteWrite = %x", rsp)
	}
	host.mu.Lock()
	written := string(host.gattValues[0x0003])
	host.mu.Unlock()
	if written != "hello" {
		t.Fatalf("ExecuteWrite stored %q, want hello", written)
	}

	// 6. CCCD write invokes GattSetNotify and Notification pushes 0x1B PDU.
	rsp = send([]byte{att.WriteRequestCode, 0x04, 0x00, 0x01, 0x00})
	if len(rsp) != 1 || rsp[0] != att.WriteResponseCode {
		t.Fatalf("CCCD write = %x", rsp)
	}
	host.mu.Lock()
	cccd := host.notifyState[0x0003]
	host.mu.Unlock()
	if cccd != 0x0001 {
		t.Fatalf("host notify state = %#x, want 0x0001", cccd)
	}

	bridge.pushNotification(0x0003, []byte{0x64}, false)
	notif := awaitReply()
	if len(notif) != 4 || notif[0] != att.HandleValueNotificationCode ||
		binary.LittleEndian.Uint16(notif[1:3]) != 0x0003 || notif[3] != 0x64 {
		t.Fatalf("notification PDU = %x", notif)
	}

	// 7. Pipelined WriteCommands preserve strict FIFO order and flush before ReadRequest.
	wantSeq := []string{"p0", "p1", "p2", "p3", "p4", "p5", "p6", "p7"}
	for _, pkt := range wantSeq {
		bridge.handlePDU(append([]byte{att.WriteCommandCode, 0x03, 0x00}, pkt...))
	}
	readAfter := send([]byte{att.ReadRequestCode, 0x03, 0x00})
	if len(readAfter) != 3 || readAfter[0] != att.ReadResponseCode || string(readAfter[1:]) != "p7" {
		t.Fatalf("Read after pipelined WriteCommands = %x (%q), want p7", readAfter, string(readAfter[1:]))
	}
	host.mu.Lock()
	gotLog := append([]string(nil), host.writeLog...)
	host.mu.Unlock()
	if len(gotLog) != len(wantSeq) {
		t.Fatalf("WriteCommand log = %v, want %v", gotLog, wantSeq)
	}
	for i := range wantSeq {
		if gotLog[i] != wantSeq[i] {
			t.Fatalf("WriteCommand[%d] = %q, want %q (all=%v)", i, gotLog[i], wantSeq[i], gotLog)
		}
	}
}

func TestSDPResponderAndRFCOMMChannelLookup(t *testing.T) {
	host := newMockBluetoothHost()
	sockPath := startMockHost(t, host)
	stack, err := NewStack(nil, sockPath, nil)
	if err != nil {
		t.Fatalf("NewStack: %v", err)
	}
	defer stack.Close()

	bindings := stack.registerSDPChannels("AA:BB:CC:DD:EE:FF", []string{sppUUID})
	if len(bindings) != 1 || bindings[0].channel != 1 {
		t.Fatalf("bindings = %+v", bindings)
	}
	if got := stack.lookupRFCOMMUUID("aa:bb:cc:dd:ee:ff", 1); got != sppUUID {
		t.Fatalf("lookupRFCOMMUUID = %q, want %q", got, sppUUID)
	}

	sdp := newSDPResponder(bindings)
	// Query SDP_SVC_SEARCH_ATTR_REQ for PublicBrowseRoot (0x1002).
	pattern := encodeSDPSeq(encodeSDPUUID16(sdpUUIDPublicGroup))
	attrList := encodeSDPSeq([]byte{0x0A, 0x00, 0x00, 0xFF, 0xFF})
	var params []byte
	params = append(params, pattern...)
	params = binary.BigEndian.AppendUint16(params, 512)
	params = append(params, attrList...)
	params = append(params, 0) // empty continuation state
	rsp := sdp.handlePDU(encodeSDPPDU(sdpSvcSearchAttrReq, 0x0042, params))
	if len(rsp) < 8 || rsp[0] != sdpSvcSearchAttrRsp || binary.BigEndian.Uint16(rsp[1:3]) != 0x0042 {
		t.Fatalf("SDP SearchAttr response = %x", rsp)
	}

	// Verify pagination with tiny maxAttrByteCount reassembles full attribute list.
	var smallParams []byte
	smallParams = append(smallParams, pattern...)
	smallParams = binary.BigEndian.AppendUint16(smallParams, 10)
	smallParams = append(smallParams, attrList...)
	smallParams = append(smallParams, 0)
	var assembled []byte
	cont := []byte{}
	for step := range 32 {
		var p []byte
		p = append(p, pattern...)
		p = binary.BigEndian.AppendUint16(p, 10)
		p = append(p, attrList...)
		p = append(p, byte(len(cont)))
		p = append(p, cont...)
		chunkRsp := sdp.handlePDU(encodeSDPPDU(sdpSvcSearchAttrReq, uint16(step+1), p))
		if chunkRsp[0] != sdpSvcSearchAttrRsp {
			t.Fatalf("step %d unexpected PDU %#x", step, chunkRsp[0])
		}
		cnt := int(binary.BigEndian.Uint16(chunkRsp[5:7]))
		assembled = append(assembled, chunkRsp[7:7+cnt]...)
		cLen := int(chunkRsp[7+cnt])
		cont = chunkRsp[8+cnt : 8+cnt+cLen]
		if cLen == 0 {
			break
		}
	}
	fullCount := int(binary.BigEndian.Uint16(rsp[5:7]))
	if !bytes.Equal(assembled, rsp[7:7+fullCount]) {
		t.Fatalf("paginated SDP mismatch: got %d bytes, want %d bytes", len(assembled), fullCount)
	}
}

func TestATTClientIntrospection(t *testing.T) {
	host := newMockBluetoothHost()
	sockPath := startMockHost(t, host)
	stack, err := NewStack(nil, sockPath, nil)
	if err != nil {
		t.Fatalf("NewStack: %v", err)
	}
	defer stack.Close()

	// Wire attClientBridge directly to an in-memory attServerBridge to verify
	// full GATT DB introspection end-to-end.
	srcDB := &bluetoothpb.GattDatabase{
		Services: []*bluetoothpb.GattServiceInfo{
			{
				StartHandle: 0x0001,
				EndHandle:   0x0004,
				Uuid:        "0000180d-0000-1000-8000-00805f9b34fb",
				Primary:     true,
				Characteristics: []*bluetoothpb.GattCharacteristicInfo{
					{
						DeclarationHandle: 0x0002,
						ValueHandle:       0x0003,
						Uuid:              "00002a37-0000-1000-8000-00805f9b34fb",
						Properties:        0x12,
						Descriptors: []*bluetoothpb.GattDescriptorInfo{
							{Handle: 0x0004, Uuid: "00002902-0000-1000-8000-00805f9b34fb"},
						},
					},
				},
			},
		},
	}

	client := newATTClientBridge(stack)
	defer client.close()

	peerBD, _ := parseBDAddr("11:22:33:44:55:66")
	localSrv := newATTServerBridge(stack, "local", peerBD, linux.BDADDR_LE_PUBLIC, 23, srcDB, client.onLocalPDU, nil)
	defer localSrv.close()
	if err := client.attachConn(localSrv.handlePDU); err != nil {
		t.Fatalf("attachConn: %v", err)
	}

	done := make(chan *bluetoothpb.GattDatabase, 1)
	go func() {
		db, err := client.discoverDatabase()
		if err == nil {
			done <- db
		}
	}()

	select {
	case got := <-done:
		if len(got.GetServices()) != 1 || got.Services[0].GetUuid() != "0000180d-0000-1000-8000-00805f9b34fb" {
			t.Fatalf("discovered services = %+v", got.GetServices())
		}
		chars := got.Services[0].GetCharacteristics()
		if len(chars) != 1 || chars[0].GetValueHandle() != 0x0003 || len(chars[0].GetDescriptors()) != 1 {
			t.Fatalf("discovered characteristics = %+v", chars)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("ATT client introspection timed out")
	}
}
