//go:build linux

package interop_test

import (
	"bytes"
	stdctx "context"
	"encoding/binary"
	"errors"
	"fmt"
	"path/filepath"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/go/sentry/pkg/sentry/extensions/bluetooth"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/socket"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	btInteropRunfile = "_main/runtime/bluetooth/rust/bt_interop_server"

	btProtoL2CAP  = 0
	btProtoRFCOMM = 3

	hciDevNone        = 0xffff
	hciChannelControl = 3
	bdAddrLEPublic    = 0x01

	hciIoctlDevUp       = 0x400448c9
	hciIoctlDevDown     = 0x400448ca
	hciIoctlGetDevInfo  = 0x800448d3
	hciIoctlGetConnList = 0x800448d4

	hciFlagUp      = 1 << 0
	hciFlagRunning = 1 << 2
	hciLinkLE      = 0x80
)

func btSessionCount(t *testing.T, srv *rustInteropServer) int {
	t.Helper()
	srv.sendCmd(t, "SESSIONS\n")
	line := srv.readLine(t)
	if !strings.HasPrefix(line, "SESSIONS ") {
		t.Fatalf("unexpected SESSIONS reply: %q", line)
	}
	n, err := strconv.Atoi(strings.TrimSpace(strings.TrimPrefix(line, "SESSIONS ")))
	if err != nil {
		t.Fatalf("parse SESSIONS reply %q: %v", line, err)
	}
	return n
}

func formatBDAddr(addr []byte) string {
	return fmt.Sprintf("%02x:%02x:%02x:%02x:%02x:%02x",
		addr[5], addr[4], addr[3], addr[2], addr[1], addr[0])
}

func makeSockAddrHCI(dev, channel uint16) []byte {
	buf := make([]byte, 6)
	binary.LittleEndian.PutUint16(buf[0:2], linux.AF_BLUETOOTH)
	binary.LittleEndian.PutUint16(buf[2:4], dev)
	binary.LittleEndian.PutUint16(buf[4:6], channel)
	return buf
}

func makeSockAddrL2(psm uint16, bdaddr [6]byte, cid uint16, addrType uint8) []byte {
	buf := make([]byte, 14)
	binary.LittleEndian.PutUint16(buf[0:2], linux.AF_BLUETOOTH)
	binary.LittleEndian.PutUint16(buf[2:4], psm)
	copy(buf[4:10], bdaddr[:])
	binary.LittleEndian.PutUint16(buf[10:12], cid)
	buf[12] = addrType
	return buf
}

func makeSockAddrRC(bdaddr [6]byte, channel uint8) []byte {
	buf := make([]byte, 10)
	binary.LittleEndian.PutUint16(buf[0:2], linux.AF_BLUETOOTH)
	copy(buf[2:8], bdaddr[:])
	buf[8] = channel
	return buf
}

func readSocketWithWait(t *testing.T, task *kernel.Task, fd *vfs.FileDescription, dst []byte) int {
	t.Helper()
	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	if err := fd.EventRegister(&e); err != nil {
		t.Fatalf("EventRegister: %v", err)
	}
	defer fd.EventUnregister(&e)

	deadline := time.After(3 * time.Second)
	for {
		n, err := fd.Read(task, usermem.BytesIOSequence(dst), vfs.ReadOptions{})
		if err == nil {
			return int(n)
		}
		if !errors.Is(err, linuxerr.ErrWouldBlock) {
			t.Fatalf("socket Read: %v", err)
		}
		select {
		case <-ch:
		case <-deadline:
			t.Fatal("timed out waiting for Bluetooth socket payload")
		}
	}
}

func queryHCIDevInfo(t *testing.T, task *kernel.Task, hciFD *vfs.FileDescription) (addr string, flags uint32) {
	t.Helper()
	mem := &usermem.BytesIO{Bytes: make([]byte, 256)}
	const off = 16
	if err := invokeIoctl(t, task, hciFD, mem, hciIoctlGetDevInfo, hostarch.Addr(off)); err != nil {
		t.Fatalf("HCIGETDEVINFO: %v", err)
	}
	return formatBDAddr(mem.Bytes[off+10 : off+16]), binary.LittleEndian.Uint32(mem.Bytes[off+16 : off+20])
}

func TestBluetoothInteropAdapterSignalDevCtlAndSysfs(t *testing.T) {
	sockPath := filepath.Join(shortSockDir(t, "bt-sig"), "bt.sock")
	srv := startRustServer(t, btInteropRunfile, sockPath, "")

	var stack *bluetooth.Stack
	env := newInteropEnv(t, func(k *kernel.Kernel) error {
		var err error
		stack, err = bluetooth.Install(k, sockPath, nil)
		return err
	})
	defer bluetooth.Remove(env.kernel, stack)

	hciFD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_RAW, bluetooth.BTProtoHCI)
	if serr != nil {
		t.Fatalf("socket(AF_BLUETOOTH, HCI): %v", serr)
	}
	defer hciFD.DecRef(env.task)

	addr, flags := queryHCIDevInfo(t, env.task, hciFD)
	if addr != "11:22:33:44:55:66" || flags&(hciFlagUp|hciFlagRunning) != hciFlagUp|hciFlagRunning {
		t.Fatalf("HCIGETDEVINFO = (addr=%s, flags=%#x)", addr, flags)
	}
	if cnt := btSessionCount(t, srv); cnt != 1 {
		t.Fatalf("active sessions on Rust host = %d, want 1", cnt)
	}

	mem := &usermem.BytesIO{Bytes: make([]byte, 64)}
	if err := invokeIoctl(t, env.task, hciFD, mem, hciIoctlDevUp, 0); err != nil {
		t.Fatalf("HCIDEVUP while powered = %v", err)
	}
	if err := invokeIoctl(t, env.task, hciFD, mem, hciIoctlDevDown, 0); !errors.Is(err, linuxerr.ERFKILL) {
		t.Fatalf("HCIDEVDOWN = %v, want ERFKILL", err)
	}

	// Verify unsolicited dev.asl.Bluetooth1.AdapterChanged signal updates cached sysfs & ioctl state.
	srv.sendCmd(t, "PUSH_OFF\n")
	custom := &sys.CustomSysfs{}
	stack.PopulateSysfs(custom)
	hciDir := custom.Devices["virtual"].Dirs["bluetooth"].Dirs["hci0"]
	deadline := time.Now().Add(3 * time.Second)
	for {
		var addrBuf bytes.Buffer
		if err := hciDir.Dynamic["address"](nil, &addrBuf); err != nil {
			t.Fatalf("sysfs address: %v", err)
		}
		if addrBuf.String() == "01:02:03:04:05:06\n" {
			break
		}
		if time.Now().After(deadline) {
			t.Fatalf("sysfs address did not update: %q", addrBuf.String())
		}
		time.Sleep(10 * time.Millisecond)
	}
	if target := custom.Class["bluetooth"].Symlinks["hci0"]; target != "../../devices/virtual/bluetooth/hci0" {
		t.Fatalf("sysfs class symlink = %q", target)
	}
	if err := invokeIoctl(t, env.task, hciFD, mem, hciIoctlDevUp, 0); !errors.Is(err, linuxerr.ERFKILL) {
		t.Fatalf("HCIDEVUP while unpowered = %v, want ERFKILL", err)
	}
}

func TestBluetoothInteropMgmtGattStreamAndListen(t *testing.T) {
	sockPath := filepath.Join(shortSockDir(t, "bt-io"), "bt.sock")
	srv := startRustServer(t, btInteropRunfile, sockPath, "")

	var stack *bluetooth.Stack
	env := newInteropEnv(t, func(k *kernel.Kernel) error {
		var err error
		stack, err = bluetooth.Install(k, sockPath, nil)
		return err
	})
	removed := false
	defer func() {
		if !removed {
			bluetooth.Remove(env.kernel, stack)
		}
	}()

	buf := make([]byte, 512)

	// 1. HCI MGMT channel via Bind(HCI_CHANNEL_CONTROL) + real Rust MGMT READ_VERSION command.
	hciFD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_RAW, bluetooth.BTProtoHCI)
	if serr != nil {
		t.Fatalf("socket(HCI): %v", serr)
	}
	defer hciFD.DecRef(env.task)
	hciSock := hciFD.Impl().(socket.Socket)
	if serr := hciSock.Bind(env.task, makeSockAddrHCI(hciDevNone, hciChannelControl)); serr != nil {
		t.Fatalf("HCI Bind(CONTROL): %v", serr)
	}
	if _, err := hciFD.Write(env.task, usermem.BytesIOSequence([]byte{0x01, 0x00, 0xFF, 0xFF, 0x00, 0x00}), vfs.WriteOptions{}); err != nil {
		t.Fatalf("send MGMT READ_VERSION: %v", err)
	}
	n := readSocketWithWait(t, env.task, hciFD, buf)
	if n < 12 || binary.LittleEndian.Uint16(buf[0:2]) != 0x0001 || buf[8] != 0x00 || buf[9] != 1 {
		t.Fatalf("MGMT READ_VERSION reply = %x", buf[:n])
	}

	// 2. Connect error mapping (L2CAP psm=0, cid=0 -> EOPNOTSUPP via errno:<N>).
	badL2FD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_SEQPACKET, btProtoL2CAP)
	if serr != nil {
		t.Fatalf("socket(L2CAP): %v", serr)
	}
	if serr := badL2FD.Impl().(socket.Socket).Connect(env.task, makeSockAddrL2(0, [6]byte{}, 0, 0), true); serr == nil || serr.ToLinux() != linuxerr.EOPNOTSUPP.Errno() {
		badL2FD.DecRef(env.task)
		t.Fatalf("bad L2CAP connect = %v, want EOPNOTSUPP", serr)
	}
	badL2FD.DecRef(env.task)

	// 3. Connect GATT (CID=4) backed by real LGPL libbluez_shared.so bt_att + gatt_db.
	peer := [6]byte{0xFF, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA}
	gattFD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_SEQPACKET, btProtoL2CAP)
	if serr != nil {
		t.Fatalf("socket(L2CAP GATT): %v", serr)
	}
	defer gattFD.DecRef(env.task)
	if serr := gattFD.Impl().(socket.Socket).Connect(env.task, makeSockAddrL2(0, peer, 4, bdAddrLEPublic), true); serr != nil {
		t.Fatalf("GATT Connect: %v", serr)
	}

	// Verify HCIGETCONNLIST reports the active LE GATT connection.
	connMem := &usermem.BytesIO{Bytes: make([]byte, 128)}
	binary.LittleEndian.PutUint16(connMem.Bytes[16:18], 0)
	binary.LittleEndian.PutUint16(connMem.Bytes[18:20], 4)
	if err := invokeIoctl(t, env.task, hciFD, connMem, hciIoctlGetConnList, hostarch.Addr(16)); err != nil {
		t.Fatalf("HCIGETCONNLIST: %v", err)
	}
	if num := binary.LittleEndian.Uint16(connMem.Bytes[18:20]); num != 1 || !bytes.Equal(connMem.Bytes[22:28], peer[:]) || connMem.Bytes[28] != hciLinkLE {
		t.Fatalf("HCIGETCONNLIST = num=%d peer=%x type=%#x", num, connMem.Bytes[22:28], connMem.Bytes[28])
	}

	// ExchangeMTURequest(0x02, 247) -> ExchangeMTUResponse(0x03, 247).
	if _, err := gattFD.Write(env.task, usermem.BytesIOSequence([]byte{0x02, 0xF7, 0x00}), vfs.WriteOptions{}); err != nil {
		t.Fatalf("send ATT ExchangeMTU: %v", err)
	}
	n = readSocketWithWait(t, env.task, gattFD, buf)
	if !bytes.Equal(buf[:n], []byte{0x03, 0xF7, 0x00}) {
		t.Fatalf("ATT ExchangeMTU resp = %x", buf[:n])
	}

	// ReadRequest(0x0A, handle 0x0012) -> ReadResponse(0x0B, 0x64).
	if _, err := gattFD.Write(env.task, usermem.BytesIOSequence([]byte{0x0A, 0x12, 0x00}), vfs.WriteOptions{}); err != nil {
		t.Fatalf("send ATT ReadReq: %v", err)
	}
	n = readSocketWithWait(t, env.task, gattFD, buf)
	if !bytes.Equal(buf[:n], []byte{0x0B, 0x64}) {
		t.Fatalf("ATT ReadResp = %x", buf[:n])
	}

	// 4. Connect RFCOMM stream backed by NativeStreamHandle relay.
	rcFD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_STREAM, btProtoRFCOMM)
	if serr != nil {
		t.Fatalf("socket(RFCOMM): %v", serr)
	}
	defer rcFD.DecRef(env.task)
	if serr := rcFD.Impl().(socket.Socket).Connect(env.task, makeSockAddrRC(peer, 1), true); serr != nil {
		t.Fatalf("RFCOMM Connect: %v", serr)
	}
	if _, err := rcFD.Write(env.task, usermem.BytesIOSequence([]byte("hello")), vfs.WriteOptions{}); err != nil {
		t.Fatalf("send RFCOMM payload: %v", err)
	}
	n = readSocketWithWait(t, env.task, rcFD, buf)
	if string(buf[:n]) != "rust:hello" {
		t.Fatalf("RFCOMM echo = %q, want rust:hello", buf[:n])
	}

	// 5. L2CAP Listen -> Incoming D-Bus signal -> Accept -> SCM_RIGHTS echo.
	listenFD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_SEQPACKET, btProtoL2CAP)
	if serr != nil {
		t.Fatalf("socket(L2CAP listen): %v", serr)
	}
	defer listenFD.DecRef(env.task)
	listenSock := listenFD.Impl().(socket.Socket)
	if serr := listenSock.Listen(env.task, 4); serr != nil {
		t.Fatalf("L2CAP Listen: %v", serr)
	}
	localSA, _, serr := listenSock.GetSockName(env.task)
	if serr != nil {
		t.Fatalf("GetSockName: %v", serr)
	}
	localBytes := make([]byte, localSA.SizeBytes())
	localSA.MarshalUnsafe(localBytes)
	if assignedPSM := binary.LittleEndian.Uint16(localBytes[2:4]); assignedPSM != 0x0081 {
		t.Fatalf("assigned PSM = %#x, want 0x0081", assignedPSM)
	}

	e, ch := waiter.NewChannelEntry(waiter.ReadableEvents)
	if err := listenFD.EventRegister(&e); err != nil {
		t.Fatalf("listen EventRegister: %v", err)
	}
	var (
		accFDNum int32
		peerSA   linux.SockAddr
	)
	acceptDeadline := time.After(3 * time.Second)
	for {
		accFDNum, peerSA, _, serr = listenSock.Accept(env.task, true, 0, false)
		if serr == nil {
			break
		}
		if serr != syserr.ErrWouldBlock {
			listenFD.EventUnregister(&e)
			t.Fatalf("L2CAP Accept: %v", serr)
		}
		select {
		case <-ch:
		case <-acceptDeadline:
			listenFD.EventUnregister(&e)
			t.Fatal("timed out waiting for Incoming D-Bus signal")
		}
	}
	listenFD.EventUnregister(&e)

	peerBytes := make([]byte, peerSA.SizeBytes())
	peerSA.MarshalUnsafe(peerBytes)
	if gotPeer := formatBDAddr(peerBytes[4:10]); gotPeer != "aa:bb:cc:dd:ee:ff" {
		t.Fatalf("accepted peer = %s, want aa:bb:cc:dd:ee:ff", gotPeer)
	}
	accFD := env.task.GetFile(accFDNum)
	if accFD == nil {
		t.Fatalf("accepted fd %d missing from task FDTable", accFDNum)
	}
	defer accFD.DecRef(env.task)
	if _, err := accFD.Write(env.task, usermem.BytesIOSequence([]byte("ping")), vfs.WriteOptions{}); err != nil {
		t.Fatalf("send accepted payload: %v", err)
	}
	n = readSocketWithWait(t, env.task, accFD, buf)
	if string(buf[:n]) != "acc:ping" {
		t.Fatalf("accepted echo = %q, want acc:ping", buf[:n])
	}

	// 6. Removing the Go Stack terminates the P2P D-Bus session cleanly on Rust host.
	bluetooth.Remove(env.kernel, stack)
	removed = true
	deadline := time.Now().Add(3 * time.Second)
	for btSessionCount(t, srv) != 0 {
		if time.Now().After(deadline) {
			t.Fatalf("Rust session count did not drop to 0: %d", btSessionCount(t, srv))
		}
		time.Sleep(20 * time.Millisecond)
	}
}

func TestBluetoothInteropSelfHealOnMissingAndStaleSocket(t *testing.T) {
	t.Run("ENOENT", func(t *testing.T) {
		sockPath := filepath.Join(shortSockDir(t, "b"), "m.sock")
		var healed atomic.Int32
		var stack *bluetooth.Stack
		env := newInteropEnv(t, func(k *kernel.Kernel) error {
			var err error
			stack, err = bluetooth.Install(k, sockPath, func(stdctx.Context) error {
				if healed.Add(1) == 1 {
					startRustServer(t, btInteropRunfile, sockPath, "")
				}
				return nil
			})
			return err
		})
		defer bluetooth.Remove(env.kernel, stack)

		hciFD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_RAW, bluetooth.BTProtoHCI)
		if serr != nil {
			t.Fatalf("socket(HCI): %v", serr)
		}
		defer hciFD.DecRef(env.task)

		addr, _ := queryHCIDevInfo(t, env.task, hciFD)
		if healed.Load() == 0 {
			t.Fatal("expected ensureHost to be invoked for ENOENT socket")
		}
		if addr != "11:22:33:44:55:66" {
			t.Fatalf("bdaddr after ENOENT self-heal = %s", addr)
		}
	})

	t.Run("StaleECONNREFUSED", func(t *testing.T) {
		sockPath := filepath.Join(shortSockDir(t, "b"), "s.sock")
		fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_STREAM|unix.SOCK_CLOEXEC, 0)
		if err != nil {
			t.Fatalf("socket: %v", err)
		}
		if err := unix.Bind(fd, &unix.SockaddrUnix{Name: sockPath}); err != nil {
			_ = unix.Close(fd)
			t.Fatalf("bind stale socket: %v", err)
		}
		_ = unix.Close(fd)

		var healed atomic.Int32
		var stack *bluetooth.Stack
		env := newInteropEnv(t, func(k *kernel.Kernel) error {
			var err error
			stack, err = bluetooth.Install(k, sockPath, func(stdctx.Context) error {
				if healed.Add(1) == 1 {
					startRustServer(t, btInteropRunfile, sockPath, "")
				}
				return nil
			})
			return err
		})
		defer bluetooth.Remove(env.kernel, stack)

		hciFD, serr := socket.New(env.task, linux.AF_BLUETOOTH, linux.SOCK_RAW, bluetooth.BTProtoHCI)
		if serr != nil {
			t.Fatalf("socket(HCI): %v", serr)
		}
		defer hciFD.DecRef(env.task)

		addr, _ := queryHCIDevInfo(t, env.task, hciFD)
		if healed.Load() == 0 {
			t.Fatal("expected ensureHost to be invoked for stale ECONNREFUSED socket")
		}
		if addr != "11:22:33:44:55:66" {
			t.Fatalf("bdaddr after ECONNREFUSED self-heal = %s", addr)
		}
	})
}
