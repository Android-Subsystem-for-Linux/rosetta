//go:build linux || android

package bluetooth

import (
	"bufio"
	"bytes"
	stdctx "context"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/sys"
	"gvisor.dev/gvisor/pkg/syserr"
)

type rustInteropServer struct {
	cmd   *exec.Cmd
	stdin io.WriteCloser
	lines <-chan string
	mu    sync.Mutex
	done  bool
}

func findInteropServerBinary() string {
	const rel = "_main/runtime/bluetooth/native/bt_interop_server"
	for _, env := range []string{"TEST_SRCDIR", "RUNFILES_DIR"} {
		if base := os.Getenv(env); base != "" {
			cand := filepath.Join(base, rel)
			if _, err := os.Stat(cand); err == nil {
				return cand
			}
		}
	}
	return ""
}

func startRustInteropServer(t *testing.T, sockPath string) *rustInteropServer {
	t.Helper()
	bin := findInteropServerBinary()
	if bin == "" {
		t.Skip("bt_interop_server runfile not available on this target")
	}
	cmd := exec.Command(bin, sockPath)
	cmd.Stderr = os.Stderr
	stdin, err := cmd.StdinPipe()
	if err != nil {
		t.Fatalf("stdin pipe: %v", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatalf("stdout pipe: %v", err)
	}
	if err := cmd.Start(); err != nil {
		t.Fatalf("start bt_interop_server: %v", err)
	}

	lines := make(chan string, 16)
	go func() {
		defer close(lines)
		sc := bufio.NewScanner(stdout)
		for sc.Scan() {
			lines <- sc.Text()
		}
	}()

	srv := &rustInteropServer{cmd: cmd, stdin: stdin, lines: lines}
	t.Cleanup(srv.Close)

	select {
	case line, ok := <-lines:
		if !ok || strings.TrimSpace(line) != "READY" {
			t.Fatalf("unexpected bt_interop_server banner: %q (ok=%v)", line, ok)
		}
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for bt_interop_server READY")
	}
	return srv
}

func (s *rustInteropServer) Close() {
	s.mu.Lock()
	if s.done {
		s.mu.Unlock()
		return
	}
	s.done = true
	s.mu.Unlock()
	_ = s.stdin.Close()
	_ = s.cmd.Wait()
}

func (s *rustInteropServer) pushOff(t *testing.T) {
	t.Helper()
	if _, err := io.WriteString(s.stdin, "PUSH_OFF\n"); err != nil {
		t.Fatalf("send PUSH_OFF: %v", err)
	}
}

func (s *rustInteropServer) sessionCount(t *testing.T) int {
	t.Helper()
	if _, err := io.WriteString(s.stdin, "SESSIONS\n"); err != nil {
		t.Fatalf("send SESSIONS: %v", err)
	}
	select {
	case line, ok := <-s.lines:
		if !ok || !strings.HasPrefix(line, "SESSIONS ") {
			t.Fatalf("unexpected SESSIONS reply: %q (ok=%v)", line, ok)
		}
		n, err := strconv.Atoi(strings.TrimSpace(strings.TrimPrefix(line, "SESSIONS ")))
		if err != nil {
			t.Fatalf("parse SESSIONS reply %q: %v", line, err)
		}
		return n
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for SESSIONS reply")
		return -1
	}
}

func sendSeqFrame(fd int, pkt []byte) error {
	return unix.Sendmsg(fd, pkt, nil, nil, unix.MSG_NOSIGNAL)
}

func recvSeqFrame(fd int, buf []byte) (int, error) {
	for {
		n, _, _, _, err := unix.Recvmsg(fd, buf, nil, 0)
		if errors.Is(err, unix.EINTR) {
			continue
		}
		if err != nil {
			return 0, err
		}
		if n == 0 {
			return 0, unix.ECONNRESET
		}
		return n, nil
	}
}

func TestSockAddrParsing(t *testing.T) {
	hciBytes := make([]byte, linux.SockAddrHCISize)
	binary.LittleEndian.PutUint16(hciBytes[0:2], linux.AF_BLUETOOTH)
	binary.LittleEndian.PutUint16(hciBytes[2:4], linux.HCI_DEV_NONE)
	binary.LittleEndian.PutUint16(hciBytes[4:6], linux.HCI_CHANNEL_CONTROL)
	hci, serr := parseSockAddrHCI(hciBytes)
	if serr != nil || hci.Dev != linux.HCI_DEV_NONE || hci.Channel != linux.HCI_CHANNEL_CONTROL {
		t.Fatalf("parseSockAddrHCI = (%+v, %v)", hci, serr)
	}
	if _, serr := parseSockAddrHCI([]byte{0, 0}); serr != syserr.ErrInvalidArgument {
		t.Fatalf("short HCI sockaddr = %v, want EINVAL", serr)
	}

	l2Bytes := make([]byte, 14)
	binary.LittleEndian.PutUint16(l2Bytes[0:2], linux.AF_BLUETOOTH)
	binary.LittleEndian.PutUint16(l2Bytes[2:4], 0x0081)
	copy(l2Bytes[4:10], []byte{1, 2, 3, 4, 5, 6})
	binary.LittleEndian.PutUint16(l2Bytes[10:12], 4)
	l2Bytes[12] = linux.BDADDR_LE_PUBLIC
	l2, serr := parseSockAddrL2(l2Bytes)
	if serr != nil || l2.PSM != 0x0081 || l2.CID != 4 || l2.BDAddrType != linux.BDADDR_LE_PUBLIC {
		t.Fatalf("parseSockAddrL2 = (%+v, %v)", l2, serr)
	}

	rcBytes := make([]byte, 10)
	binary.LittleEndian.PutUint16(rcBytes[0:2], linux.AF_BLUETOOTH)
	copy(rcBytes[2:8], []byte{6, 5, 4, 3, 2, 1})
	rcBytes[8] = 3
	rc, serr := parseSockAddrRC(rcBytes)
	if serr != nil || rc.Channel != 3 || rc.BDAddr != [6]byte{6, 5, 4, 3, 2, 1} {
		t.Fatalf("parseSockAddrRC = (%+v, %v)", rc, serr)
	}
}

func TestP2PDBusAdapterSignalDevCtlAndSysfs(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "bt.sock")
	srv := startRustInteropServer(t, sockPath)

	stack, err := NewStack(nil, sockPath, nil)
	if err != nil {
		t.Fatalf("NewStack: %v", err)
	}
	defer stack.Close()

	snap := stack.refreshAdapter()
	if !snap.poweredAndPermitted() || formatBDAddrLower(snap.bdaddr) != "11:22:33:44:55:66" {
		t.Fatalf("refreshAdapter = %+v (addr=%s)", snap, formatBDAddrLower(snap.bdaddr))
	}
	if cnt := srv.sessionCount(t); cnt != 1 {
		t.Fatalf("active sessions on Rust host = %d, want 1", cnt)
	}

	if err := stack.hciDevCtl(btHciCtlUp); err != nil {
		t.Fatalf("hciDevCtl(UP) while powered = %v", err)
	}
	if err := stack.hciDevCtl(btHciCtlDown); !errors.Is(err, linuxerr.ERFKILL) {
		t.Fatalf("hciDevCtl(DOWN) = %v, want ERFKILL", err)
	}

	// Verify unsolicited dev.asl.Bluetooth1.AdapterChanged signal updates cached state.
	srv.pushOff(t)
	deadline := time.Now().Add(3 * time.Second)
	for formatBDAddrLower(stack.controllerBDAddr()) != "01:02:03:04:05:06" {
		if time.Now().After(deadline) {
			t.Fatalf("cached bdaddr did not update: %s", formatBDAddrLower(stack.controllerBDAddr()))
		}
		time.Sleep(10 * time.Millisecond)
	}
	if err := stack.hciDevCtl(btHciCtlUp); !errors.Is(err, linuxerr.ERFKILL) {
		t.Fatalf("hciDevCtl(UP) while unpowered = %v, want ERFKILL", err)
	}

	// Verify sysfs exposes /sys/class/bluetooth/hci0 and dynamic address.
	custom := &sys.CustomSysfs{}
	stack.PopulateSysfs(custom)
	hciDir := custom.Devices["virtual"].Dirs["bluetooth"].Dirs["hci0"]
	var addrBuf bytes.Buffer
	if err := hciDir.Dynamic["address"](nil, &addrBuf); err != nil {
		t.Fatalf("sysfs address: %v", err)
	}
	if got := addrBuf.String(); got != "01:02:03:04:05:06\n" {
		t.Fatalf("sysfs address = %q, want 01:02:03:04:05:06\\n", got)
	}
	if target := custom.Class["bluetooth"].Symlinks["hci0"]; target != "../../devices/virtual/bluetooth/hci0" {
		t.Fatalf("sysfs class symlink = %q", target)
	}
}

func TestP2PDBusInteropMgmtGattStreamAndListen(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "bt.sock")
	srv := startRustInteropServer(t, sockPath)

	stack, err := NewStack(nil, sockPath, nil)
	if err != nil {
		t.Fatalf("NewStack: %v", err)
	}

	ctx, cancel := stdctx.WithTimeout(stdctx.Background(), 5*time.Second)
	defer cancel()
	buf := make([]byte, 512)

	// 1. OpenMgmt via SCM_RIGHTS + real Rust MGMT READ_VERSION command.
	mgmtFD, serr := stack.openMgmt(ctx)
	if serr != nil {
		t.Fatalf("openMgmt: %v", serr)
	}
	defer func() { _ = unix.Close(mgmtFD) }()
	if err := sendSeqFrame(mgmtFD, []byte{0x01, 0x00, 0xFF, 0xFF, 0x00, 0x00}); err != nil {
		t.Fatalf("send MGMT READ_VERSION: %v", err)
	}
	n, err := recvSeqFrame(mgmtFD, buf)
	if err != nil || n < 12 || binary.LittleEndian.Uint16(buf[0:2]) != 0x0001 || buf[8] != 0x00 || buf[9] != 1 {
		t.Fatalf("MGMT READ_VERSION reply = (%x, %v)", buf[:n], err)
	}

	// 2. Connect error mapping (L2CAP psm=0, cid=0 -> EOPNOTSUPP via errno:<N>).
	if _, _, serr := stack.connect(ctx, connectParams{proto: uint16(linux.BTPROTO_L2CAP)}); serr == nil || serr.ToLinux() != linuxerr.EOPNOTSUPP.Errno() {
		t.Fatalf("bad L2CAP connect = %v, want EOPNOTSUPP", serr)
	}

	// 3. Connect GATT (CID=4) backed by real LGPL libbluez_shared.so bt_att + gatt_db.
	peer := [6]byte{0xFF, 0xEE, 0xDD, 0xCC, 0xBB, 0xAA}
	gattFD, gattResp, serr := stack.connect(ctx, connectParams{
		proto:      uint16(linux.BTPROTO_L2CAP),
		cid:        4,
		bdaddrType: linux.BDADDR_LE_PUBLIC,
		bdaddr:     peer,
	})
	if serr != nil || gattResp.mtu != 247 {
		t.Fatalf("GATT connect = (%+v, %v)", gattResp, serr)
	}
	defer func() { _ = unix.Close(gattFD) }()

	conns := stack.getConnList()
	if len(conns) != 1 || conns[0].bdaddr != peer || conns[0].linkType != 1 {
		t.Fatalf("getConnList after GATT connect = %+v", conns)
	}

	// ExchangeMTURequest(0x02, 247) -> ExchangeMTUResponse(0x03, 247).
	if err := sendSeqFrame(gattFD, []byte{0x02, 0xF7, 0x00}); err != nil {
		t.Fatalf("send ATT ExchangeMTU: %v", err)
	}
	n, err = recvSeqFrame(gattFD, buf)
	if err != nil || !bytes.Equal(buf[:n], []byte{0x03, 0xF7, 0x00}) {
		t.Fatalf("ATT ExchangeMTU resp = (%x, %v)", buf[:n], err)
	}

	// ReadRequest(0x0A, handle 0x0012) -> ReadResponse(0x0B, 0x64).
	if err := sendSeqFrame(gattFD, []byte{0x0A, 0x12, 0x00}); err != nil {
		t.Fatalf("send ATT ReadReq: %v", err)
	}
	n, err = recvSeqFrame(gattFD, buf)
	if err != nil || !bytes.Equal(buf[:n], []byte{0x0B, 0x64}) {
		t.Fatalf("ATT ReadResp = (%x, %v)", buf[:n], err)
	}

	// 4. Connect RFCOMM stream backed by NativeStreamHandle relay.
	rcFD, rcResp, serr := stack.connect(ctx, connectParams{
		proto:   uint16(linux.BTPROTO_RFCOMM),
		bdaddr:  peer,
		channel: 1,
	})
	if serr != nil || rcResp.mtu != 512 {
		t.Fatalf("RFCOMM connect = (%+v, %v)", rcResp, serr)
	}
	defer func() { _ = unix.Close(rcFD) }()
	if err := sendSeqFrame(rcFD, []byte("hello")); err != nil {
		t.Fatalf("send RFCOMM payload: %v", err)
	}
	n, err = recvSeqFrame(rcFD, buf)
	if err != nil || string(buf[:n]) != "rust:hello" {
		t.Fatalf("RFCOMM echo = (%q, %v)", buf[:n], err)
	}

	// 5. Listen -> Incoming D-Bus signal -> Accept -> SCM_RIGHTS echo.
	listenerSock := &btSocket{}
	listenerID, assignedPSM, serr := stack.listen(ctx, listenParams{
		proto: uint16(linux.BTPROTO_L2CAP),
	})
	if serr != nil || assignedPSM != 0x0081 {
		t.Fatalf("listen = (id=%d, psm=0x%x, err=%v)", listenerID, assignedPSM, serr)
	}
	stack.registerListener(listenerID, listenerSock)
	defer func() {
		stack.unregisterListener(listenerID)
		stack.closeListener(listenerID)
	}()

	var inc pendingBTConn
	deadline := time.Now().Add(3 * time.Second)
	for {
		listenerSock.mu.Lock()
		if len(listenerSock.acceptQueue) > 0 {
			inc = listenerSock.acceptQueue[0]
			listenerSock.mu.Unlock()
			break
		}
		listenerSock.mu.Unlock()
		if time.Now().After(deadline) {
			t.Fatal("timed out waiting for Incoming D-Bus signal")
		}
		time.Sleep(10 * time.Millisecond)
	}
	if inc.mtu != 517 || formatBDAddrLower(inc.bdaddr) != "aa:bb:cc:dd:ee:ff" {
		t.Fatalf("incoming = %+v", inc)
	}

	accFD, accResp, serr := stack.accept(ctx, inc.token)
	if serr != nil || accResp.mtu != 517 {
		t.Fatalf("accept = (%+v, %v)", accResp, serr)
	}
	defer func() { _ = unix.Close(accFD) }()
	if err := sendSeqFrame(accFD, []byte("ping")); err != nil {
		t.Fatalf("send accepted payload: %v", err)
	}
	n, err = recvSeqFrame(accFD, buf)
	if err != nil || string(buf[:n]) != "acc:ping" {
		t.Fatalf("accepted echo = (%q, %v)", buf[:n], err)
	}

	// 6. Closing the Go Stack terminates the P2P D-Bus session cleanly on Rust host.
	stack.Close()
	deadline = time.Now().Add(3 * time.Second)
	for srv.sessionCount(t) != 0 {
		if time.Now().After(deadline) {
			t.Fatalf("Rust session count did not drop to 0: %s", fmt.Sprintf("%d", srv.sessionCount(t)))
		}
		time.Sleep(20 * time.Millisecond)
	}
}
