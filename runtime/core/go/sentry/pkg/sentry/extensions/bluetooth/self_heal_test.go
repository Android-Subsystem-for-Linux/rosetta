//go:build linux || android

package bluetooth

import (
	stdctx "context"
	"os"
	"path/filepath"
	"sync/atomic"
	"testing"

	"golang.org/x/sys/unix"
)

func shortBtSockDir(t *testing.T) string {
	t.Helper()
	dir, err := os.MkdirTemp("", "b")
	if err != nil {
		t.Fatalf("MkdirTemp: %v", err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(dir) })
	return dir
}

func TestStackSelfHealOnMissingAndStaleSocket(t *testing.T) {
	if findInteropServerBinary() == "" {
		t.Skip("bt_interop_server runfile not available on this target")
	}
	t.Run("ENOENT", func(t *testing.T) {
		sockPath := filepath.Join(shortBtSockDir(t), "m.sock")
		var healed atomic.Int32
		stack, err := NewStack(nil, sockPath, func(stdctx.Context) error {
			if healed.Add(1) == 1 {
				startRustInteropServer(t, sockPath)
			}
			return nil
		})
		if err != nil {
			t.Fatalf("NewStack: %v", err)
		}
		defer stack.Close()

		snap := stack.refreshAdapter()
		if healed.Load() == 0 {
			t.Fatal("expected ensureHost to be invoked for ENOENT socket")
		}
		if formatBDAddrLower(snap.bdaddr) != "11:22:33:44:55:66" {
			t.Fatalf("bdaddr after ENOENT self-heal = %s", formatBDAddrLower(snap.bdaddr))
		}
	})

	t.Run("StaleECONNREFUSED", func(t *testing.T) {
		sockPath := filepath.Join(shortBtSockDir(t), "s.sock")
		// Bind and close a UNIX stream socket without unlinking to leave a stale socket inode.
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
		stack, err := NewStack(nil, sockPath, func(stdctx.Context) error {
			if healed.Add(1) == 1 {
				startRustInteropServer(t, sockPath)
			}
			return nil
		})
		if err != nil {
			t.Fatalf("NewStack: %v", err)
		}
		defer stack.Close()

		snap := stack.refreshAdapter()
		if healed.Load() == 0 {
			t.Fatal("expected ensureHost to be invoked for stale ECONNREFUSED socket")
		}
		if formatBDAddrLower(snap.bdaddr) != "11:22:33:44:55:66" {
			t.Fatalf("bdaddr after ECONNREFUSED self-heal = %s", formatBDAddrLower(snap.bdaddr))
		}
	})
}
