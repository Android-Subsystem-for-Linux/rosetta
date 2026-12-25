// Package proxy contains the process-local interfaces implemented by Android.
package proxy

import "context"

// USBEndpoint describes one USB endpoint reported by Android UsbManager.
//
//gobind:record
type USBEndpoint struct {
	Address       uint32
	Attributes    uint32
	MaxPacketSize uint32
	Interval      uint32
}

// USBInterface describes one USB interface alternate setting reported by Android UsbManager.
//
//gobind:record
type USBInterface struct {
	IfaceNumber   uint32
	AltSetting    uint32
	IfaceClass    uint32
	IfaceSubclass uint32
	IfaceProtocol uint32
	IfaceName     string
	Endpoints     []USBEndpoint
}

// USBConfig describes one USB configuration reported by Android UsbManager.
//
//gobind:record
type USBConfig struct {
	ConfigValue uint32
	Attributes  uint32
	MaxPowerMa  uint32
	Interfaces  []USBInterface
}

// USBDeviceSnapshot carries structured metadata for one attached Android UsbDevice.
//
//gobind:record
type USBDeviceSnapshot struct {
	DeviceID       uint32
	BusNum         uint32
	DevNum         uint32
	VendorID       uint32
	ProductID      uint32
	BcdUSB         uint32
	DeviceClass    uint32
	DeviceSubclass uint32
	DeviceProtocol uint32
	HasPermission  bool
	Manufacturer   string
	Product        string
	Serial         string
	Configs        []USBConfig
}

// USBOpenResult carries an owned FD_CLOEXEC kernel usbdevfs descriptor and
// hardware metadata returned by Android UsbManager.openDevice().
//
//gobind:record
type USBOpenResult struct {
	// FD is an owned FD_CLOEXEC usbdevfs descriptor on success, or -1 on error.
	FD int64
	// Errno is 0 on success, or a positive Linux errno (ENODEV, EACCES, EIO).
	Errno int64
	// Serial is the hardware serial string queried after permission was granted.
	Serial string
	// RawDescriptors holds UsbDeviceConnection.getRawDescriptors() bytes.
	RawDescriptors []byte
}

// USBHost provides in-process Android UsbManager device open and FGS lease
// accounting for Sentry's virtual /dev/bus/usb host controller.
//
//gobind:export
type USBHost interface {
	// OpenUSBDevice requests Android USB permission (when requestPermission is
	// true), opens the kernel usbdevfs descriptor via F_DUPFD_CLOEXEC, and
	// increments the host's active USB FD count for connectedDevice FGS leasing.
	OpenUSBDevice(ctx context.Context, deviceID int64, requestPermission bool) (USBOpenResult, error)
	// ReleaseUSBLease decrements the host's active USB FD count once the kernel
	// usbdevfs descriptor has been closed, releasing the FGS lease when zero.
	ReleaseUSBLease()
}
