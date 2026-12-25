//go:build linux || android

package usb

import (
	"encoding/binary"
	"errors"
	"runtime"
	"unsafe"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/extensions/internal/hostdev"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/hostarch"
	"gvisor.dev/gvisor/pkg/sentry/arch"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/usermem"
)

// Ioctl implements vfs.FileDescriptionImpl.Ioctl for Linux usbdevfs.
func (fd *usbdevFD) Ioctl(ctx context.Context, io usermem.IO, _ uintptr, args arch.SyscallArguments) (uintptr, error) {
	cmd := args[1].Uint()
	arg := args[2].Pointer()

	if connExSize, ok := isConnInfoExIoctl(cmd); ok {
		return fd.ioctlConnInfoEx(ctx, io, arg, connExSize)
	}

	switch cmd {
	case usbdevfsGetCapabilities:
		return fd.ioctlGetCapabilities(ctx, io, arg)
	case usbdevfsGetSpeed:
		return fd.ioctlGetSpeed()
	case usbdevfsConnectInfo:
		return fd.ioctlConnectInfo(ctx, io, arg)
	case usbdevfsGetDriver:
		return fd.ioctlGetDriver(ctx, io, arg)
	}

	if fd.readOnly || fd.hostFD < 0 {
		return 0, linuxerr.EPERM
	}

	switch cmd {
	case usbdevfsControl:
		return fd.ioctlControl(ctx, io, arg)
	case usbdevfsBulk:
		return fd.ioctlBulk(ctx, io, arg)
	case usbdevfsSubmitURB:
		return 0, fd.ioctlSubmitURB(ctx, io, arg)
	case usbdevfsDiscardURB:
		return 0, fd.ioctlDiscardURB(arg)
	case usbdevfsReapURB:
		return 0, fd.ioctlReapURB(ctx, io, arg, true)
	case usbdevfsReapURBNDelay:
		return 0, fd.ioctlReapURB(ctx, io, arg, false)
	case usbdevfsClaimInterface,
		usbdevfsReleaseInterface,
		usbdevfsClaimPort,
		usbdevfsReleasePort,
		usbdevfsDropPrivileges:
		return fd.ioctlUint32(ctx, io, cmd, arg, false)
	case usbdevfsResetEP, usbdevfsClearHalt:
		return fd.ioctlUint32(ctx, io, cmd, arg, true)
	case usbdevfsSetConfiguration:
		return fd.ioctlSetConfiguration(ctx, io, arg)
	case usbdevfsSetInterface:
		return fd.ioctlFixedBuf(ctx, io, cmd, arg, sizeSetInterface, true, false)
	case usbdevfsReset:
		return fd.ioctlNoArg(ctx, cmd, true)
	case usbdevfsDisconnectClaim:
		return fd.ioctlFixedBuf(ctx, io, cmd, arg, sizeDisconnectClaim, true, false)
	case usbdevfsIoctl:
		return fd.ioctlNested(ctx, io, arg)
	case usbdevfsAllocStreams, usbdevfsFreeStreams:
		return fd.ioctlStreams(ctx, io, cmd, arg)
	case usbdevfsHubPortInfo:
		return fd.ioctlFixedBuf(ctx, io, cmd, arg, sizeHubPortInfo, false, true)
	case usbdevfsDiscSignal,
		usbdevfsForbidSuspend,
		usbdevfsAllowSuspend,
		usbdevfsWaitForResume:
		return 0, linuxerr.EOPNOTSUPP
	default:
		return 0, linuxerr.ENOTTY
	}
}

func hostIoctlAddr(fd int, cmd uint32, addr uintptr) (uintptr, error) {
	r1, _, errno := unix.Syscall(unix.SYS_IOCTL, uintptr(fd), uintptr(cmd), addr)
	if errno != 0 {
		return 0, linuxerr.ErrorFromUnix(errno)
	}
	return r1, nil
}

func hostIoctlPtr(fd int, cmd uint32, ptr unsafe.Pointer) (uintptr, error) {
	r1, _, errno := unix.Syscall(unix.SYS_IOCTL, uintptr(fd), uintptr(cmd), uintptr(ptr))
	runtime.KeepAlive(ptr)
	if errno != 0 {
		return 0, linuxerr.ErrorFromUnix(errno)
	}
	return r1, nil
}

func hostIoctlSleepingAddr(ctx context.Context, fd int, cmd uint32, addr uintptr) (uintptr, error) {
	if t := kernel.TaskFromContext(ctx); t != nil {
		t.UninterruptibleSleepStart()
		defer t.UninterruptibleSleepFinish()
	}
	return hostIoctlAddr(fd, cmd, addr)
}

func hostIoctlSleepingPtr(ctx context.Context, fd int, cmd uint32, ptr unsafe.Pointer) (uintptr, error) {
	if t := kernel.TaskFromContext(ctx); t != nil {
		t.UninterruptibleSleepStart()
		defer t.UninterruptibleSleepFinish()
	}
	return hostIoctlPtr(fd, cmd, ptr)
}

func (fd *usbdevFD) ioctlNoArg(ctx context.Context, cmd uint32, sleep bool) (uintptr, error) {
	if sleep {
		return hostIoctlSleepingAddr(ctx, fd.hostFD, cmd, 0)
	}
	return hostIoctlAddr(fd.hostFD, cmd, 0)
}

func (fd *usbdevFD) ioctlUint32(ctx context.Context, io usermem.IO, cmd uint32, addr hostarch.Addr, sleep bool) (uintptr, error) {
	var raw [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, raw[:], len(raw)); err != nil {
		return 0, err
	}
	val := binary.LittleEndian.Uint32(raw[:])
	if sleep {
		return hostIoctlSleepingPtr(ctx, fd.hostFD, cmd, unsafe.Pointer(&val))
	}
	return hostIoctlPtr(fd.hostFD, cmd, unsafe.Pointer(&val))
}

func (fd *usbdevFD) ioctlSetConfiguration(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uintptr, error) {
	var raw [4]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, raw[:], len(raw)); err != nil {
		return 0, err
	}
	val := binary.LittleEndian.Uint32(raw[:])
	r1, err := hostIoctlSleepingPtr(ctx, fd.hostFD, usbdevfsSetConfiguration, unsafe.Pointer(&val))
	if err == nil {
		if val == 0xffffffff {
			fd.hub.updateActiveConfig(fd.deviceID, 0)
		} else if val <= 255 {
			fd.hub.updateActiveConfig(fd.deviceID, uint8(val))
		}
	}
	return r1, err
}

func (fd *usbdevFD) ioctlFixedBuf(ctx context.Context, io usermem.IO, cmd uint32, addr hostarch.Addr, size int, sleep, copyOut bool) (uintptr, error) {
	buf := make([]byte, size)
	if !copyOut {
		if err := hostdev.CopyInStruct(ctx, io, addr, buf, size); err != nil {
			return 0, err
		}
	}
	var (
		r1  uintptr
		err error
	)
	if sleep {
		r1, err = hostIoctlSleepingPtr(ctx, fd.hostFD, cmd, unsafe.Pointer(&buf[0]))
	} else {
		r1, err = hostIoctlPtr(fd.hostFD, cmd, unsafe.Pointer(&buf[0]))
	}
	if err != nil {
		return 0, err
	}
	if copyOut {
		if err := hostdev.CopyOutStruct(ctx, io, addr, buf, size); err != nil {
			return 0, err
		}
	}
	return r1, nil
}

func (fd *usbdevFD) ioctlGetCapabilities(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uintptr, error) {
	caps := supportedCapsMask
	if fd.hostFD >= 0 {
		var hostCaps uint32
		if _, err := hostIoctlPtr(fd.hostFD, usbdevfsGetCapabilities, unsafe.Pointer(&hostCaps)); err != nil {
			return 0, err
		}
		caps = hostCaps & supportedCapsMask
	}
	var out [4]byte
	binary.LittleEndian.PutUint32(out[:], caps)
	return 0, hostdev.CopyOutStruct(ctx, io, addr, out[:], len(out))
}

func (fd *usbdevFD) ioctlGetSpeed() (uintptr, error) {
	if fd.hostFD >= 0 {
		return hostIoctlAddr(fd.hostFD, usbdevfsGetSpeed, 0)
	}
	if fd.isRootHub {
		fd.hub.mu.RLock()
		bus, ok := fd.hub.buses[fd.busNum]
		superSpeed := ok && bus.superSpeed
		fd.hub.mu.RUnlock()
		if !ok {
			return 0, linuxerr.ENODEV
		}
		if superSpeed {
			return uintptr(speedSuper), nil
		}
		return uintptr(speedHigh), nil
	}
	rec, ok := fd.hub.getDevice(fd.deviceID)
	if !ok {
		return 0, linuxerr.ENODEV
	}
	return uintptr(rec.speedCode), nil
}

func (fd *usbdevFD) ioctlConnectInfo(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uintptr, error) {
	var out [sizeConnectInfo]byte
	if fd.isRootHub {
		binary.LittleEndian.PutUint32(out[0:4], 1)
		return 0, hostdev.CopyOutStruct(ctx, io, addr, out[:], len(out))
	}
	rec, ok := fd.hub.getDevice(fd.deviceID)
	if !ok {
		return 0, linuxerr.ENODEV
	}
	// Always expose guest virtual devnum while querying live slow-speed bit from hostFD.
	binary.LittleEndian.PutUint32(out[0:4], uint32(rec.devNum))
	if fd.hostFD >= 0 {
		var hostOut [sizeConnectInfo]byte
		if _, err := hostIoctlPtr(fd.hostFD, usbdevfsConnectInfo, unsafe.Pointer(&hostOut[0])); err != nil {
			return 0, err
		}
		out[4] = hostOut[4]
	} else if rec.speedCode == speedLow {
		out[4] = 1
	}
	return 0, hostdev.CopyOutStruct(ctx, io, addr, out[:], len(out))
}

func (fd *usbdevFD) ioctlConnInfoEx(ctx context.Context, io usermem.IO, addr hostarch.Addr, size uint32) (uintptr, error) {
	if size == 0 || size > maxConnInfoExSize {
		return 0, linuxerr.EINVAL
	}
	var info [sizeConnInfoEx]byte
	binary.LittleEndian.PutUint32(info[0:4], sizeConnInfoEx)
	if fd.isRootHub {
		fd.hub.mu.RLock()
		bus, ok := fd.hub.buses[fd.busNum]
		superSpeed := ok && bus.superSpeed
		fd.hub.mu.RUnlock()
		if !ok {
			return 0, linuxerr.ENODEV
		}
		binary.LittleEndian.PutUint32(info[4:8], uint32(fd.busNum))
		binary.LittleEndian.PutUint32(info[8:12], 1)
		if superSpeed {
			binary.LittleEndian.PutUint32(info[12:16], uint32(speedSuper))
		} else {
			binary.LittleEndian.PutUint32(info[12:16], uint32(speedHigh))
		}
	} else {
		rec, ok := fd.hub.getDevice(fd.deviceID)
		if !ok {
			return 0, linuxerr.ENODEV
		}
		speed := uint32(rec.speedCode)
		if fd.hostFD >= 0 {
			var hostInfo [sizeConnInfoEx]byte
			cmd := (iocRead << 30) | (sizeConnInfoEx << 16) | (usbdevfsMagic << 8) | usbdevfsConnInfoExNr
			if _, err := hostIoctlPtr(fd.hostFD, cmd, unsafe.Pointer(&hostInfo[0])); err == nil {
				speed = binary.LittleEndian.Uint32(hostInfo[12:16])
			} else if !errors.Is(err, linuxerr.ENOTTY) {
				return 0, err
			}
		}
		// Keep bus/dev/port consistent with /dev/bus/usb and /sys/bus/usb/devices.
		binary.LittleEndian.PutUint32(info[4:8], uint32(rec.busNum))
		binary.LittleEndian.PutUint32(info[8:12], uint32(rec.devNum))
		binary.LittleEndian.PutUint32(info[12:16], speed)
		info[16] = 1
		info[17] = rec.portNum
	}
	n := min(int(size), sizeConnInfoEx)
	if err := hostdev.CopyOutStruct(ctx, io, addr, info[:n], n); err != nil {
		return 0, err
	}
	return sizeConnInfoEx, nil
}

func (fd *usbdevFD) ioctlGetDriver(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uintptr, error) {
	if fd.readOnly || fd.hostFD < 0 {
		return 0, linuxerr.ENODATA
	}
	var buf [sizeGetDriver]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, buf[:4], 4); err != nil {
		return 0, err
	}
	if _, err := hostIoctlPtr(fd.hostFD, usbdevfsGetDriver, unsafe.Pointer(&buf[0])); err != nil {
		return 0, err
	}
	return 0, hostdev.CopyOutStruct(ctx, io, addr, buf[:], len(buf))
}

func (fd *usbdevFD) ioctlNested(ctx context.Context, io usermem.IO, addr hostarch.Addr) (uintptr, error) {
	var raw [sizeIoctl]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, raw[:], len(raw)); err != nil {
		return 0, err
	}
	subCode := binary.LittleEndian.Uint32(raw[offIoctlCode : offIoctlCode+4])
	if subCode != usbdevfsDisconnect && subCode != usbdevfsConnect {
		return 0, linuxerr.ENOTTY
	}
	// Linux ignores data for DISCONNECT/CONNECT; clear it before forwarding to host.
	clear(raw[offIoctlData : offIoctlData+8])
	return hostIoctlSleepingPtr(ctx, fd.hostFD, usbdevfsIoctl, unsafe.Pointer(&raw[0]))
}

func (fd *usbdevFD) ioctlStreams(ctx context.Context, io usermem.IO, cmd uint32, addr hostarch.Addr) (uintptr, error) {
	var hdr [sizeStreamsHeader]byte
	if err := hostdev.CopyInStruct(ctx, io, addr, hdr[:], len(hdr)); err != nil {
		return 0, err
	}
	numEps := binary.LittleEndian.Uint32(hdr[4:8])
	if numEps == 0 || numEps > maxStreamEndpoints {
		return 0, linuxerr.EINVAL
	}
	buf := make([]byte, sizeStreamsHeader+int(numEps))
	// Preserve the validated header bytes to prevent TOCTOU overwrite of num_eps.
	copy(buf[:sizeStreamsHeader], hdr[:])
	if err := hostdev.CopyInStruct(ctx, io, addr+sizeStreamsHeader, buf[sizeStreamsHeader:], int(numEps)); err != nil {
		return 0, err
	}
	return hostIoctlSleepingPtr(ctx, fd.hostFD, cmd, unsafe.Pointer(&buf[0]))
}
