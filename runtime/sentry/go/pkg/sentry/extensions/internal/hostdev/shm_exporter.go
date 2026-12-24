//go:build linux || android

package hostdev

import (
	"errors"
	"fmt"
	"strings"
	"sync"

	"github.com/godbus/dbus/v5"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/syserr"
)

const (
	// ShmObjectPath is the D-Bus object path exported by ShmExporter on P2P connections.
	ShmObjectPath dbus.ObjectPath = "/dev/asl/Shm"
	// ShmInterfaceName is the D-Bus interface name exported by ShmExporter.
	ShmInterfaceName = "dev.asl.Shm1"
	// ShmSinkObjectPath is the peer D-Bus object path receiving delivered host memfds.
	ShmSinkObjectPath dbus.ObjectPath = "/dev/asl/ShmSink"
	// ShmSinkInterfaceName is the peer D-Bus interface name receiving delivered host memfds.
	ShmSinkInterfaceName = "dev.asl.ShmSink1"
)

// ShmExporter exports a container's native tmpfs `/dev/shm/<key>` files as host
// memfds over any P2P D-Bus connection implementing `dev.asl.ShmSink1`.
//
// Outbound synchronous `ShmSink1.Deliver(reqID, dupFD)` is used instead of
// returning `dbus.UnixFD` from `Export` because `godbus/dbus/v5@v5.2.4` invokes
// `WriteMsgUnix` after the handler returns (racing `file.DecRef`) and never
// closes returned `UnixFD` values after sending.
type ShmExporter struct {
	k      *kernel.Kernel
	creds  *auth.Credentials
	mns    *vfs.MountNamespace
	mu     sync.Mutex
	closed bool
	wg     sync.WaitGroup
}

// Close rejects new Lookup calls and waits for all in-flight Lookup handlers
// to finish before the caller releases MountNamespace references.
func (e *ShmExporter) Close() {
	e.mu.Lock()
	e.closed = true
	e.mu.Unlock()
	e.wg.Wait()
}

func (e *ShmExporter) enterLookup() bool {
	e.mu.Lock()
	if e.closed {
		e.mu.Unlock()
		return false
	}
	e.wg.Add(1)
	e.mu.Unlock()
	return true
}

func (e *ShmExporter) leaveLookup() {
	e.wg.Done()
}

// NewShmExporter constructs a generic container `/dev/shm` exporter backed by
// the container's root mount namespace and root credentials (`CAP_DAC_OVERRIDE`).
func NewShmExporter(k *kernel.Kernel, creds *auth.Credentials, mns *vfs.MountNamespace) *ShmExporter {
	return &ShmExporter{
		k:     k,
		creds: creds,
		mns:   mns,
	}
}

// ExportOn registers `dev.asl.Shm1` at `/dev/asl/Shm` on conn.
func (e *ShmExporter) ExportOn(conn *dbus.Conn) error {
	h := &shmExportHandler{
		exp:  e,
		conn: conn,
		sink: NewShmSink1(conn.Object(ShmSinkInterfaceName, ShmSinkObjectPath)),
	}
	return conn.Export(h, ShmObjectPath, ShmInterfaceName)
}

type shmExportHandler struct {
	exp  *ShmExporter
	conn *dbus.Conn
	sink *ShmSink1
}

// Lookup resolves `/dev/shm/<key>` without following symlinks, promotes the
// tmpfs regular file to a host memfd, dup-transfers it synchronously via
// `ShmSink1.Deliver(reqID, dupFD)`, and immediately closes the dup and drops
// the VFS file reference before returning.
func (h *shmExportHandler) Lookup(reqID uint64, key string) *dbus.Error {
	if err := validateShmKey(key); err != nil {
		return dbusErrnoError(unix.EINVAL, err.Error())
	}
	if !h.exp.enterLookup() {
		return dbusErrnoError(unix.ECANCELED, "shm exporter is closed")
	}
	defer h.exp.leaveLookup()
	if h.exp.k == nil || h.exp.creds == nil || h.exp.mns == nil {
		return dbusErrnoError(unix.EIO, "shm exporter is not initialized")
	}

	ctx := h.exp.k.SupervisorContext()
	root := h.exp.mns.Root(ctx)
	defer root.DecRef(ctx)

	pop := &vfs.PathOperation{
		Root:               root,
		Start:              root,
		Path:               fspath.Parse("/dev/shm/" + key),
		FollowFinalSymlink: false,
	}
	opts := &vfs.OpenOptions{
		Flags: linux.O_RDWR | linux.O_NOFOLLOW,
	}
	fd, err := h.exp.k.VFS().OpenAt(ctx, h.exp.creds, pop, opts)
	if err != nil {
		return errToDbusError(err)
	}
	defer fd.DecRef(ctx)

	stat, err := fd.Stat(ctx, vfs.StatOptions{Mask: linux.STATX_TYPE})
	if err != nil {
		return errToDbusError(err)
	}
	if (stat.Mode & linux.S_IFMT) != linux.S_IFREG {
		return dbusErrnoError(unix.EINVAL, fmt.Sprintf("/dev/shm/%s is not a regular file", key))
	}

	ok, err := tmpfs.PrepareHostMemFD(fd)
	if err != nil {
		return errToDbusError(err)
	}
	if !ok {
		return dbusErrnoError(unix.EINVAL, fmt.Sprintf("/dev/shm/%s is not a tmpfs regular file", key))
	}
	hostFD, ok := tmpfs.HostMemFD(fd)
	if !ok || hostFD < 0 {
		return dbusErrnoError(unix.EIO, fmt.Sprintf("/dev/shm/%s has no promoted host memfd", key))
	}

	dupFD, err := unix.FcntlInt(uintptr(hostFD), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		return errToDbusError(err)
	}
	defer func() { _ = unix.Close(dupFD) }()

	if err := h.sink.Deliver(h.conn.Context(), reqID, dbus.UnixFD(dupFD)); err != nil {
		var dbusErr dbus.Error
		if errors.As(err, &dbusErr) {
			return &dbusErr
		}
		return dbusErrnoError(unix.EIO, fmt.Sprintf("ShmSink1.Deliver failed: %v", err))
	}
	return nil
}

func validateShmKey(key string) error {
	if key == "" || key == "." || key == ".." {
		return fmt.Errorf("invalid shm key %q", key)
	}
	if strings.ContainsAny(key, "/\\\x00") {
		return fmt.Errorf("shm key %q must be a single path segment", key)
	}
	return nil
}

func errToDbusError(err error) *dbus.Error {
	var errno unix.Errno
	if errors.As(err, &errno) && errno != 0 {
		return dbusErrnoError(errno, err.Error())
	}
	if se := syserr.FromError(err); se != nil {
		if code := unix.Errno(se.ToLinux()); code != 0 {
			return dbusErrnoError(code, err.Error())
		}
	}
	return dbusErrnoError(unix.EIO, err.Error())
}

func dbusErrnoError(errno unix.Errno, msg string) *dbus.Error {
	name := unix.ErrnoName(errno)
	if name == "" {
		name = fmt.Sprintf("E%d", int(errno))
	}
	return dbus.NewError(DbusErrorPrefix+name, []any{msg})
}
