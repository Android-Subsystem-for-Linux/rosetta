//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"net"
	"os"
	"path/filepath"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"golang.org/x/sys/unix"
	"google.golang.org/grpc"
)

func waitForControllerAddr(t *testing.T, s *Stack, want string) {
	t.Helper()
	deadline := time.Now().Add(5 * time.Second)
	for time.Now().Before(deadline) {
		if got := formatBDAddr(s.controllerBDAddr()); got == want {
			return
		}
		time.Sleep(20 * time.Millisecond)
	}
	t.Fatalf("controller address = %s, want %s", formatBDAddr(s.controllerBDAddr()), want)
}

func leaveStaleUnixSocket(t *testing.T, path string) {
	t.Helper()
	_ = os.Remove(path)
	fd, err := unix.Socket(unix.AF_UNIX, unix.SOCK_STREAM, 0)
	if err != nil {
		t.Fatalf("socket(AF_UNIX): %v", err)
	}
	if err := unix.Bind(fd, &unix.SockaddrUnix{Name: path}); err != nil {
		_ = unix.Close(fd)
		t.Fatalf("bind(%s): %v", path, err)
	}
	_ = unix.Close(fd)
}

func TestStackSelfHealOnMissingAndStaleSocket(t *testing.T) {
	sockPath := filepath.Join(t.TempDir(), "bt.sock")

	var mu sync.Mutex
	var activeSrv *grpc.Server
	var activeLis net.Listener
	var healCount atomic.Int32

	stopActive := func() {
		mu.Lock()
		srv, lis := activeSrv, activeLis
		activeSrv, activeLis = nil, nil
		mu.Unlock()
		if srv != nil {
			srv.Stop()
		}
		if lis != nil {
			_ = lis.Close()
		}
	}
	t.Cleanup(stopActive)

	startOnSock := func(addr string) error {
		_ = os.Remove(sockPath)
		lis, err := net.Listen("unix", sockPath)
		if err != nil {
			return err
		}
		host := newMockBluetoothHost()
		host.adapter.Address = addr
		srv := grpc.NewServer()
		bluetoothpb.RegisterBluetoothHostServer(srv, host)
		mu.Lock()
		activeSrv = srv
		activeLis = lis
		mu.Unlock()
		go func() { _ = srv.Serve(lis) }()
		return nil
	}

	// Phase 1: bt.sock does not exist (ENOENT) -> dial must trigger ensureHost.
	addrs := []string{"AA:BB:CC:DD:EE:01", "AA:BB:CC:DD:EE:02"}
	ensureHost := func(stdctx.Context) error {
		idx := int(healCount.Add(1)) - 1
		addr := addrs[min(idx, len(addrs)-1)]
		return startOnSock(addr)
	}

	stack, err := NewStack(nil, sockPath, ensureHost)
	if err != nil {
		t.Fatalf("NewStack: %v", err)
	}
	defer stack.Close()

	waitForControllerAddr(t, stack, "AA:BB:CC:DD:EE:01")
	if got := healCount.Load(); got != 1 {
		t.Fatalf("initial healCount = %d, want 1", got)
	}

	// Phase 2: host stops and leaves a stale socket inode (ECONNREFUSED) ->
	// reconnect loop must trigger ensureHost again and recover the new adapter.
	stopActive()
	leaveStaleUnixSocket(t, sockPath)

	waitForControllerAddr(t, stack, "AA:BB:CC:DD:EE:02")
	if got := healCount.Load(); got < 2 {
		t.Fatalf("post-restart healCount = %d, want >= 2", got)
	}
}
