//go:build linux || android

// Package vtpm implements virtual Linux TPM 2.0 character devices (/dev/tpm0
// and /dev/tpmrm0) bridging guest TPM 2.0 command frames over AF_UNIX
// SOCK_SEQPACKET to the host TpmTrade Employee (libtpms + AndroidKeyStore).
package vtpm

import (
	"encoding/binary"
	"fmt"
	"sync"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/internal/hostdev"
	"github.com/google/go-tpm/tpm2"
	"golang.org/x/sys/unix"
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

	tpmHandleSize = 4
)

// Device coordinates guest access to /dev/tpm0 and /dev/tpmrm0 backed by one
// persistent SOCK_SEQPACKET connection to the container's host TpmTrade.
//
// +stateify savable
type Device struct {
	rmMajor uint32

	// savedSnapshot holds the KeyStore-encrypted TPM snapshot only during
	// Kernel.SaveTo / Kernel.LoadFrom; it is always nil during normal execution.
	savedSnapshot []byte

	mu         sync.Mutex               `state:"nosave"`
	socketPath string                   `state:"nosave"`
	client     *hostdev.SeqpacketClient `state:"nosave"`
	closed     bool                     `state:"nosave"`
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

// Close disconnects the host TpmTrade socket.
func (d *Device) Close() {
	d.mu.Lock()
	d.closed = true
	c := d.client
	d.client = nil
	d.mu.Unlock()
	if c != nil {
		c.Close()
	}
}

func (d *Device) ensureClientLocked() (*hostdev.SeqpacketClient, error) {
	if d.closed {
		return nil, linuxerr.ENODEV
	}
	if d.client != nil && !d.client.Closed() {
		return d.client, nil
	}
	if d.client != nil {
		d.client.Close()
		d.client = nil
	}
	if d.socketPath == "" {
		return nil, linuxerr.ENODEV
	}
	c, err := hostdev.DialSeqpacketClient(d.socketPath, hostdev.SeqpacketConfig{
		MaxRecvSize: tpmMaxWireSize,
		MaxRecvFDs:  4,
		OnMessage:   onReplyMessage,
	})
	if err != nil {
		return nil, err
	}
	d.client = c
	return c, nil
}

func onReplyMessage(sc *hostdev.SeqpacketClient, msg []byte, fds []int) {
	if len(msg) < tpmRespHdrSize {
		hostdev.CloseFDs(fds)
		return
	}
	seq := binary.LittleEndian.Uint32(msg[tpmRespOffSeq:])
	sc.DeliverReply(seq, msg, fds, nil)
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
	pkt := make([]byte, tpmReqHdrSize+len(cmd))
	binary.LittleEndian.PutUint32(pkt[tpmReqOffOpcode:], tpmCmdTransmit)
	binary.LittleEndian.PutUint32(pkt[tpmReqOffPayloadLen:], uint32(len(cmd)))
	copy(pkt[tpmReqHdrSize:], cmd)

	reply, err := c.Call(pkt, tpmReqOffSeq)
	hostdev.CloseFDs(reply.FDs)
	if err != nil {
		return nil, linuxerr.EIO
	}
	if len(reply.Data) < tpmRespHdrSize {
		return nil, linuxerr.EIO
	}
	opcode := binary.LittleEndian.Uint32(reply.Data[tpmRespOffOpcode:])
	status := int32(binary.LittleEndian.Uint32(reply.Data[tpmRespOffStatus:]))
	payloadLen := binary.LittleEndian.Uint32(reply.Data[tpmRespOffPayloadLen:])
	if opcode != tpmRespOK {
		if status < 0 {
			return nil, linuxerr.ErrorFromUnix(unix.Errno(-status))
		}
		return nil, linuxerr.EIO
	}
	if int(payloadLen) != len(reply.Data)-tpmRespHdrSize {
		return nil, linuxerr.EIO
	}
	out := make([]byte, payloadLen)
	copy(out, reply.Data[tpmRespHdrSize:])
	return out, nil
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
		tpm2.TPMCCSequenceComplete,
		tpm2.TPMCCEventSequenceComplete:
		if len(cmd) >= tpmFrameHeaderSize+tpmHandleSize {
			h := binary.BigEndian.Uint32(cmd[tpmFrameHeaderSize : tpmFrameHeaderSize+tpmHandleSize])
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

func formatDeviceError(op string, status int32) error {
	if status < 0 {
		return fmt.Errorf("vtpm: %s failed: %w", op, unix.Errno(-status))
	}
	return fmt.Errorf("vtpm: %s failed (status=%d)", op, status)
}
