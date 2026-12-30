//go:build linux || android

// Package vtpm implements virtual Linux TPM 2.0 character devices (/dev/tpm0
// and /dev/tpmrm0) bridging guest TPM 2.0 command frames over P2P D-Bus
// (dev.asl.Tpm1) to the host TpmService Employee (libtpms + AndroidKeyStore).
package vtpm

import (
	stdctx "context"
	"encoding/binary"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"github.com/godbus/dbus/v5"
	"github.com/google/go-tpm/tpm2"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
	"gvisor.dev/gvisor/pkg/waiter"
)

const (
	// RawMajor and RawMinor identify /dev/tpm0 per Linux miscdevice ABI (10:224).
	RawMajor = linux.MISC_MAJOR
	RawMinor = 224
	// RMMinor identifies /dev/tpmrm0 per Linux drivers/char/tpm/tpm-chip.c.
	RMMinor = 65536

	tpmObjectPath      = dbus.ObjectPath("/dev/asl/Tpm")
	tpmFrameHeaderSize = 10
	tpmMaxPayloadSize  = 4096
	tpmHandleSize      = 4
)

// Device coordinates guest access to /dev/tpm0 and /dev/tpmrm0 backed by one
// persistent P2P D-Bus connection to the container's host TpmService.
//
// +stateify savable
type Device struct {
	rmMajor uint32

	// savedSnapshot holds the KeyStore-encrypted TPM snapshot only during
	// Kernel.SaveTo / Kernel.LoadFrom; it is always nil during normal execution.
	savedSnapshot []byte

	mu         sync.Mutex `state:"nosave"`
	socketPath string     `state:"nosave"`
	conn       *dbus.Conn `state:"nosave"`
	client     *Tpm1      `state:"nosave"`
	closed     bool       `state:"nosave"`
}

// NewDevice creates a virtual TPM 2.0 device bridging socketPath.
func NewDevice(socketPath string) *Device {
	return &Device{socketPath: socketPath}
}

// RMMajor returns the dynamically allocated char major for /dev/tpmrm0.
func (d *Device) RMMajor() uint32 {
	return d.rmMajor
}

// Register installs /dev/tpm0 (10:224, 0660) and /dev/tpmrm0 (<dyn>:65536, 0666).
func (d *Device) Register(vfsObj *vfs.VirtualFilesystem) error {
	rmMajor, err := vfsObj.GetDynamicCharDevMajor()
	if err != nil {
		return err
	}
	d.rmMajor = rmMajor
	if err := vfsObj.RegisterDevice(vfs.CharDevice, RawMajor, RawMinor, &rawDevice{dev: d}, &vfs.RegisterDeviceOptions{
		GroupName: "tpm",
		Pathname:  "tpm0",
		FilePerms: 0o660,
	}); err != nil {
		return err
	}
	return vfsObj.RegisterDevice(vfs.CharDevice, rmMajor, RMMinor, &rmDevice{dev: d}, &vfs.RegisterDeviceOptions{
		GroupName: "tpmrm",
		Pathname:  "tpmrm0",
		FilePerms: 0o666,
	})
}

// Close disconnects the host TpmService P2P D-Bus socket.
func (d *Device) Close() {
	d.mu.Lock()
	d.closed = true
	conn := d.conn
	d.conn = nil
	d.client = nil
	d.mu.Unlock()
	if conn != nil {
		_ = conn.Close()
	}
}

func (d *Device) ensureClientLocked() (*Tpm1, error) {
	if d.closed {
		return nil, linuxerr.ENODEV
	}
	if d.conn != nil && d.conn.Context().Err() == nil && d.client != nil {
		return d.client, nil
	}
	d.resetConnLocked()
	if d.socketPath == "" {
		return nil, linuxerr.ENODEV
	}
	conn, err := hostdev.DialP2pDbus(stdctx.Background(), d.socketPath, nil)
	if err != nil {
		return nil, err
	}
	d.conn = conn
	d.client = NewTpm1(conn.Object(InterfaceTpm1, tpmObjectPath))
	return d.client, nil
}

func (d *Device) resetConnLocked() {
	if d.conn != nil {
		_ = d.conn.Close()
		d.conn = nil
	}
	d.client = nil
}

func (d *Device) transmit(cmd []byte) ([]byte, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.transmitLocked(cmd)
}

func (d *Device) transmitLocked(cmd []byte) ([]byte, error) {
	if len(cmd) < tpmFrameHeaderSize || len(cmd) > tpmMaxPayloadSize {
		return nil, linuxerr.EINVAL
	}
	c, err := d.ensureClientLocked()
	if err != nil {
		return nil, linuxerr.EIO
	}
	resp, err := c.Transmit(stdctx.Background(), cmd)
	if err != nil {
		if !hostdev.IsDbusMethodError(err) {
			d.resetConnLocked()
		}
		return nil, hostdev.DbusErrToLinux(err, linuxerr.EIO)
	}
	if len(resp) > tpmMaxPayloadSize {
		return nil, linuxerr.EMSGSIZE
	}
	return resp, nil
}

// +stateify savable
type rawDevice struct {
	dev *Device
}

var _ vfs.Device = (*rawDevice)(nil)

func (r *rawDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	return openDeviceFD(ctx, r.dev, false, mnt, dentry, opts)
}

// +stateify savable
type rmDevice struct {
	dev *Device
}

var _ vfs.Device = (*rmDevice)(nil)

func (r *rmDevice) Open(ctx context.Context, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	return openDeviceFD(ctx, r.dev, true, mnt, dentry, opts)
}

func openDeviceFD(ctx context.Context, dev *Device, isRM bool, mnt *vfs.Mount, dentry *vfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	fd := &deviceFD{
		dev:  dev,
		isRM: isRM,
	}
	if isRM {
		fd.handles = make(map[uint32]struct{})
	}
	if err := fd.file.Init(fd, opts.Flags, auth.CredentialsFromContext(ctx), mnt, dentry, &vfs.FileDescriptionOptions{
		UseDentryMetadata: true,
		DenyPRead:         true,
		DenyPWrite:        true,
	}); err != nil {
		return nil, err
	}
	return &fd.file, nil
}

// +stateify savable
type deviceFD struct {
	vfs.FileDescriptionDefaultImpl
	vfs.DentryMetadataFileDescriptionImpl
	vfs.NoLockFD
	file vfs.FileDescription

	dev  *Device
	isRM bool

	mu      sync.Mutex `state:"nosave"`
	respBuf []byte
	respOff int
	handles map[uint32]struct{}
	events  waiter.Queue `state:"nosave"`
}

func (fd *deviceFD) Release(context.Context) {
	if !fd.isRM {
		return
	}
	fd.mu.Lock()
	toFlush := make([]uint32, 0, len(fd.handles))
	for h := range fd.handles {
		toFlush = append(toFlush, h)
	}
	clear(fd.handles)
	fd.mu.Unlock()

	for _, handle := range toFlush {
		_, _ = fd.dev.transmit(buildFlushContextCmd(handle))
	}
}

func (fd *deviceFD) Write(ctx context.Context, src usermem.IOSequence, _ vfs.WriteOptions) (int64, error) {
	n := src.NumBytes()
	if n < tpmFrameHeaderSize || n > tpmMaxPayloadSize {
		return 0, linuxerr.EINVAL
	}
	cmd := make([]byte, n)
	if _, err := src.CopyIn(ctx, cmd); err != nil {
		return 0, err
	}
	declaredSize := binary.BigEndian.Uint32(cmd[2:6])
	if int64(declaredSize) != n {
		return 0, linuxerr.EINVAL
	}
	resp, err := fd.dev.transmit(cmd)
	if err != nil {
		return 0, err
	}
	fd.mu.Lock()
	if fd.isRM {
		fd.trackRMHandlesLocked(cmd, resp)
	}
	fd.respBuf = resp
	fd.respOff = 0
	fd.mu.Unlock()
	fd.events.Notify(waiter.ReadableEvents)
	return n, nil
}

func (fd *deviceFD) Read(ctx context.Context, dst usermem.IOSequence, _ vfs.ReadOptions) (int64, error) {
	fd.mu.Lock()
	defer fd.mu.Unlock()
	if fd.respOff >= len(fd.respBuf) {
		return 0, nil
	}
	avail := fd.respBuf[fd.respOff:]
	n, err := dst.CopyOut(ctx, avail)
	if n > 0 {
		fd.respOff += n
		if fd.respOff >= len(fd.respBuf) {
			fd.respBuf = nil
			fd.respOff = 0
		}
	}
	return int64(n), err
}

func (fd *deviceFD) Readiness(mask waiter.EventMask) waiter.EventMask {
	ready := waiter.WritableEvents
	fd.mu.Lock()
	if fd.respOff < len(fd.respBuf) {
		ready |= waiter.ReadableEvents
	}
	fd.mu.Unlock()
	return ready & mask
}

func (fd *deviceFD) EventRegister(e *waiter.Entry) error {
	fd.events.EventRegister(e)
	return nil
}

func (fd *deviceFD) EventUnregister(e *waiter.Entry) {
	fd.events.EventUnregister(e)
}

func (fd *deviceFD) trackRMHandlesLocked(cmd, resp []byte) {
	if len(cmd) < tpmFrameHeaderSize || len(resp) < tpmFrameHeaderSize {
		return
	}
	rc := tpm2.TPMRC(binary.BigEndian.Uint32(resp[6:10]))
	if rc != tpm2.TPMRCSuccess {
		return
	}
	if fd.handles == nil {
		fd.handles = make(map[uint32]struct{})
	}
	cc := tpm2.TPMCC(binary.BigEndian.Uint32(cmd[6:10]))
	switch cc {
	case tpm2.TPMCCCreatePrimary,
		tpm2.TPMCCLoad,
		tpm2.TPMCCLoadExternal,
		tpm2.TPMCCCreateLoaded,
		tpm2.TPMCCContextLoad,
		tpm2.TPMCCStartAuthSession,
		tpm2.TPMCCHMACStart,
		tpm2.TPMCCHashSequenceStart:
		if len(resp) >= tpmFrameHeaderSize+tpmHandleSize {
			h := binary.BigEndian.Uint32(resp[tpmFrameHeaderSize : tpmFrameHeaderSize+tpmHandleSize])
			if isRMTrackedHandle(h) {
				fd.handles[h] = struct{}{}
			}
		}
	case tpm2.TPMCCFlushContext,
		tpm2.TPMCCSequenceComplete:
		if len(cmd) >= tpmFrameHeaderSize+tpmHandleSize {
			h := binary.BigEndian.Uint32(cmd[tpmFrameHeaderSize : tpmFrameHeaderSize+tpmHandleSize])
			delete(fd.handles, h)
		}
	case tpm2.TPMCCEventSequenceComplete:
		// Handle 0 is pcrHandle (bytes 10:14); handle 1 is sequenceHandle (bytes 14:18).
		if len(cmd) >= tpmFrameHeaderSize+2*tpmHandleSize {
			h := binary.BigEndian.Uint32(cmd[tpmFrameHeaderSize+tpmHandleSize : tpmFrameHeaderSize+2*tpmHandleSize])
			delete(fd.handles, h)
		}
	}
}

func isRMTrackedHandle(handle uint32) bool {
	switch tpm2.TPMHT(handle >> 24) {
	case tpm2.TPMHTTransient, tpm2.TPMHTHMACSession, tpm2.TPMHTPolicySession:
		return true
	default:
		return false
	}
}

func buildFlushContextCmd(handle uint32) []byte {
	var buf [tpmFrameHeaderSize + tpmHandleSize]byte
	binary.BigEndian.PutUint16(buf[0:2], uint16(tpm2.TPMSTNoSessions))
	binary.BigEndian.PutUint32(buf[2:6], uint32(len(buf)))
	binary.BigEndian.PutUint32(buf[6:10], uint32(tpm2.TPMCCFlushContext))
	binary.BigEndian.PutUint32(buf[10:14], handle)
	return buf[:]
}
