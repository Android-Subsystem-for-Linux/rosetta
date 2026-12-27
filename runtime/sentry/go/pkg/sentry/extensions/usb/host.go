//go:build linux || android

package usb

import (
	stdctx "context"

	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/hosted/proxy"
	"golang.org/x/sys/unix"
)

// Type aliases reuse the single-source gobind records from proxy without DTO conversion.
type (
	EndpointSnapshot  = proxy.USBEndpoint
	InterfaceSnapshot = proxy.USBInterface
	ConfigSnapshot    = proxy.USBConfig
	DeviceSnapshot    = proxy.USBDeviceSnapshot
)

// OpenResult is returned by Host.OpenDevice on success.
type OpenResult struct {
	FD             int
	Serial         string
	RawDescriptors []byte
}

// Host abstracts the in-process Android UsbManager bridge owned by SentryService.
type Host interface {
	OpenDevice(ctx stdctx.Context, deviceID uint32, requestPermission bool) (OpenResult, error)
	ReleaseLease()
}

func probeFDSpeed(fd int) uint8 {
	val, _, errno := unix.Syscall(unix.SYS_IOCTL, uintptr(fd), uintptr(usbdevfsGetSpeed), 0)
	if errno != 0 || val > 0xff {
		return speedUnknown
	}
	return uint8(val)
}
