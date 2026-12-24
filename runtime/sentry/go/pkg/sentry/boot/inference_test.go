//go:build linux || android

package boot

import (
	"bytes"
	stdctx "context"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev/dbusmock"
	"github.com/godbus/dbus/v5"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func countOpenFDs(t *testing.T) int {
	t.Helper()
	entries, err := os.ReadDir("/proc/self/fd")
	if err != nil {
		t.Fatalf("readdir /proc/self/fd: %v", err)
	}
	return len(entries)
}

func TestInferenceShmExportBidirectionalSealAndZeroFDLeak(t *testing.T) {
	sockDir := dbusmock.ShortTempDir(t)
	dbusSock := filepath.Join(sockDir, "dbus.sock")

	attachedCh := make(chan *dbusmock.Conn, 1)
	var deliveredMu sync.Mutex
	delivered := make(map[uint64]int)

	dbusmock.Start(t, dbusSock, func(conn *dbusmock.Conn, iface, member string, body []any) ([]any, *dbus.Error) {
		switch {
		case iface == InterfaceInference1 && member == "Attach":
			select {
			case attachedCh <- conn:
			default:
			}
			return nil, nil
		case iface == hostdev.ShmSinkInterfaceName && member == "Deliver":
			if len(body) != 2 {
				return nil, dbusmock.ErrnoError(unix.EINVAL, "unexpected Deliver args")
			}
			reqID, ok1 := body[0].(uint64)
			ufd, ok2 := body[1].(dbus.UnixFD)
			if !ok1 || !ok2 {
				return nil, dbusmock.ErrnoError(unix.EINVAL, "bad Deliver arg types")
			}
			// Retain a dup beyond dbusmock handler teardown (dbusmock closes incoming FDs on return).
			dupFD, err := unix.FcntlInt(uintptr(ufd), unix.F_DUPFD_CLOEXEC, 0)
			if err != nil {
				return nil, dbusmock.ErrnoError(unix.EIO, err.Error())
			}
			deliveredMu.Lock()
			delivered[reqID] = dupFD
			deliveredMu.Unlock()
			return nil, nil
		default:
			return nil, dbusmock.ErrnoError(unix.ENOSYS, "unexpected method")
		}
	})

	r, ctx, root, task := stageTestRuntime(
		t,
		"inference-shm-test",
		map[string]string{
			"dev.asl.inference":        "true",
			"dev.asl.inference.socket": dbusSock,
		},
		[]specs.Mount{
			{Destination: "/dev", Type: "tmpfs"},
			{Destination: "/dev/shm", Type: "tmpfs", Source: "tmpfs", Options: []string{"nosuid", "nodev", "mode=1777"}},
		},
		nil,
	)

	var peer *dbusmock.Conn
	select {
	case peer = <-attachedCh:
	case <-time.After(5 * time.Second):
		t.Fatal("timed out waiting for Sentry Inference1.Attach")
	}

	vfsObj := r.Kernel.VFS()

	// Create a normal `/dev/shm/tensor_in` file (NOT memfd_create), a symlink, and a subdir.
	shmFile, err := vfsObj.OpenAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse("/dev/shm/tensor_in"),
	}, &vfs.OpenOptions{
		Flags: linux.O_RDWR | linux.O_CREAT | linux.O_TRUNC,
		Mode:  0o600,
	})
	if err != nil {
		t.Fatalf("create /dev/shm/tensor_in: %v", err)
	}
	defer shmFile.DecRef(ctx)

	initial := []byte("hello-npu-tensor")
	if _, err := shmFile.Write(ctx, usermem.BytesIOSequence(initial), vfs.WriteOptions{}); err != nil {
		t.Fatalf("write /dev/shm/tensor_in: %v", err)
	}
	if err := vfsObj.SymlinkAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse("/dev/shm/escape_link"),
	}, "/etc/passwd"); err != nil {
		t.Fatalf("symlink /dev/shm/escape_link: %v", err)
	}
	if err := vfsObj.MkdirAt(ctx, r.RootCreds, &vfs.PathOperation{
		Root:  root,
		Start: root,
		Path:  fspath.Parse("/dev/shm/subdir"),
	}, &vfs.MkdirOptions{Mode: 0o755}); err != nil {
		t.Fatalf("mkdir /dev/shm/subdir: %v", err)
	}

	lookup := func(reqID uint64, key string) (int, *dbus.Error) {
		callCtx, cancel := stdctx.WithTimeout(stdctx.Background(), 5*time.Second)
		defer cancel()
		_, fds, derr, err := peer.Call(callCtx, hostdev.ShmObjectPath, hostdev.ShmInterfaceName, "Lookup", reqID, key)
		hostdev.CloseFDs(fds)
		if err != nil {
			t.Fatalf("Lookup(%d, %q) transport error: %v", reqID, key, err)
		}
		if derr != nil {
			return -1, derr
		}
		deliveredMu.Lock()
		fd, ok := delivered[reqID]
		delete(delivered, reqID)
		deliveredMu.Unlock()
		if !ok {
			t.Fatalf("Lookup(%d, %q) succeeded without Deliver", reqID, key)
		}
		return fd, nil
	}

	// 1. Regular /dev/shm file promotes WITHOUT default F_SEAL_SEAL, accepts F_SEAL_SHRINK,
	//    blocks guest ftruncate(0) with EPERM, and shares live mmap pages.
	hostFD, derr := lookup(1, "tensor_in")
	if derr != nil {
		t.Fatalf("Lookup(tensor_in) error: %v", derr)
	}
	seals, err := unix.FcntlInt(uintptr(hostFD), linux.F_GET_SEALS, 0)
	if err != nil {
		_ = unix.Close(hostFD)
		t.Fatalf("F_GET_SEALS: %v", err)
	}
	if seals&linux.F_SEAL_SEAL != 0 {
		_ = unix.Close(hostFD)
		t.Fatalf("ordinary /dev/shm regular file unexpectedly carried F_SEAL_SEAL (seals=%#x)", seals)
	}
	if _, err := unix.FcntlInt(uintptr(hostFD), linux.F_ADD_SEALS, linux.F_SEAL_SHRINK); err != nil {
		_ = unix.Close(hostFD)
		t.Fatalf("F_ADD_SEALS(F_SEAL_SHRINK): %v", err)
	}
	mapped, err := unix.Mmap(hostFD, 0, 4096, unix.PROT_READ|unix.PROT_WRITE, unix.MAP_SHARED)
	if err != nil {
		_ = unix.Close(hostFD)
		t.Fatalf("mmap hostFD: %v", err)
	}
	if !bytes.Equal(mapped[:len(initial)], initial) {
		t.Fatalf("mapped initial = %q, want %q", mapped[:len(initial)], initial)
	}
	updated := []byte("LIVE-ZERO-COPY!!")
	if _, err := shmFile.PWrite(task, usermem.BytesIOSequence(updated), 0, vfs.WriteOptions{}); err != nil {
		t.Fatalf("guest PWrite: %v", err)
	}
	if !bytes.Equal(mapped[:len(updated)], updated) {
		t.Fatalf("mapped after guest write = %q, want %q", mapped[:len(updated)], updated)
	}
	// Guest ftruncate(0) must now fail with EPERM instead of shrinking the host mmap.
	if err := shmFile.SetStat(task, vfs.SetStatOptions{
		Stat: linux.Statx{Mask: linux.STATX_SIZE, Size: 0},
	}); !linuxerr.Equals(linuxerr.EPERM, err) {
		t.Fatalf("guest ftruncate(0) after F_SEAL_SHRINK = %v, want EPERM", err)
	}
	_ = unix.Munmap(mapped)
	_ = unix.Close(hostFD)

	// 2. Security & error mapping checks (missing, O_NOFOLLOW symlink, directory, traversal).
	errorCases := []struct {
		key      string
		wantName string
	}{
		{"missing_key", hostdev.DbusErrorPrefix + "ENOENT"},
		{"escape_link", hostdev.DbusErrorPrefix + "ELOOP"},
		{"subdir", hostdev.DbusErrorPrefix + "EISDIR"},
		{"../passwd", hostdev.DbusErrorPrefix + "EINVAL"},
		{"a/b", hostdev.DbusErrorPrefix + "EINVAL"},
		{"", hostdev.DbusErrorPrefix + "EINVAL"},
		{".", hostdev.DbusErrorPrefix + "EINVAL"},
		{"..", hostdev.DbusErrorPrefix + "EINVAL"},
	}
	for i, tc := range errorCases {
		fd, derr := lookup(uint64(10+i), tc.key)
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		if derr == nil {
			t.Fatalf("Lookup(%q) succeeded, want %s", tc.key, tc.wantName)
		}
		if derr.Name != tc.wantName {
			t.Fatalf("Lookup(%q) error = %q, want %q (body=%v)", tc.key, derr.Name, tc.wantName, derr.Body)
		}
	}

	// 3. 500 consecutive Lookup/Deliver cycles must produce zero net FD growth and zero EBADF/UAF.
	baselineFDs := countOpenFDs(t)
	for i := uint64(100); i < 600; i++ {
		fd, derr := lookup(i, "tensor_in")
		if derr != nil {
			t.Fatalf("round %d Lookup failed: %v", i, derr)
		}
		if err := unix.Close(fd); err != nil {
			t.Fatalf("round %d close delivered fd %d: %v", i, fd, err)
		}
	}
	afterFDs := countOpenFDs(t)
	// Async MemoryFile.Destroy releasers from earlier tests may finish closing
	// memfds during the loop, so only net FD growth indicates a leak.
	if afterFDs > baselineFDs {
		t.Fatalf("FD leak across 500 Lookup/Deliver rounds: before=%d after=%d", baselineFDs, afterFDs)
	}
}

func TestCheckpointAndRestoreRejectInference(t *testing.T) {
	spec := &specs.Spec{
		Annotations: map[string]string{
			"dev.asl.inference": "true",
		},
	}
	d := kernelDeviceSet{inferenceRequested: true}
	if err := d.validateCheckpoint(spec); err == nil {
		t.Fatal("validateCheckpoint accepted dev.asl.inference, want error")
	}
	if err := validateRestoreDevices(spec, kernelOptions{inferenceSocket: "/tmp/dbus.sock"}); err == nil {
		t.Fatal("validateRestoreDevices accepted dev.asl.inference, want error")
	}
}
