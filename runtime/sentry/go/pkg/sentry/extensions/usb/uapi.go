//go:build linux || android

// Package usb implements Linux usbdevfs character devices (/dev/bus/usb/BBB/DDD),
// dynamic sysfs/udev hotplug trees, and netlink uevent broadcast bridging
// Android UsbManager (via host UsbRole P2P D-Bus dev.asl.Usb1) and real kernel
// usbdevfs file descriptors transferred over SCM_RIGHTS.
package usb

const (
	// CharMajor is Linux USB_DEVICE_MAJOR (drivers/usb/core/devio.c).
	CharMajor = uint32(189)

	// Linux ioctl direction bits.
	iocNone  = uint32(0)
	iocWrite = uint32(1)
	iocRead  = uint32(2)
	iocRW    = uint32(3)

	usbdevfsMagic = uint32('U')

	// Linux ARM64/x86_64 LP64 struct sizes (include/uapi/linux/usbdevice_fs.h).
	sizeCtrlTransfer    = 24
	sizeBulkTransfer    = 24
	sizeSetInterface    = 8
	sizeGetDriver       = 260
	sizeURB             = 56
	sizeIsoPacketDesc   = 12
	sizeDiscSignal      = 16
	sizeConnectInfo     = 8
	sizeIoctl           = 16
	sizeHubPortInfo     = 128
	sizeDisconnectClaim = 264
	sizeStreamsHeader   = 8
	sizeConnInfoEx      = 24
	maxConnInfoExSize   = 1024

	// Linux usbdevfs ioctl numbers (LP64). Note that Linux historically defines
	// several input-taking usbdevfs ioctls with _IOR and output-writing ioctls
	// with _IOW; these exact encodings match include/uapi/linux/usbdevice_fs.h.
	usbdevfsControl          = (iocRW << 30) | (sizeCtrlTransfer << 16) | (usbdevfsMagic << 8)
	usbdevfsBulk             = (iocRW << 30) | (sizeBulkTransfer << 16) | (usbdevfsMagic << 8) | 2
	usbdevfsResetEP          = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 3
	usbdevfsSetInterface     = (iocRead << 30) | (sizeSetInterface << 16) | (usbdevfsMagic << 8) | 4
	usbdevfsSetConfiguration = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 5
	usbdevfsGetDriver        = (iocWrite << 30) | (sizeGetDriver << 16) | (usbdevfsMagic << 8) | 8
	usbdevfsSubmitURB        = (iocRead << 30) | (sizeURB << 16) | (usbdevfsMagic << 8) | 10
	usbdevfsDiscardURB       = (iocNone << 30) | (usbdevfsMagic << 8) | 11
	usbdevfsReapURB          = (iocWrite << 30) | (8 << 16) | (usbdevfsMagic << 8) | 12
	usbdevfsReapURBNDelay    = (iocWrite << 30) | (8 << 16) | (usbdevfsMagic << 8) | 13
	usbdevfsDiscSignal       = (iocRead << 30) | (sizeDiscSignal << 16) | (usbdevfsMagic << 8) | 14
	usbdevfsClaimInterface   = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 15
	usbdevfsReleaseInterface = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 16
	usbdevfsConnectInfo      = (iocWrite << 30) | (sizeConnectInfo << 16) | (usbdevfsMagic << 8) | 17
	usbdevfsIoctl            = (iocRW << 30) | (sizeIoctl << 16) | (usbdevfsMagic << 8) | 18
	usbdevfsHubPortInfo      = (iocRead << 30) | (sizeHubPortInfo << 16) | (usbdevfsMagic << 8) | 19
	usbdevfsReset            = (iocNone << 30) | (usbdevfsMagic << 8) | 20
	usbdevfsClearHalt        = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 21
	usbdevfsDisconnect       = (iocNone << 30) | (usbdevfsMagic << 8) | 22
	usbdevfsConnect          = (iocNone << 30) | (usbdevfsMagic << 8) | 23
	usbdevfsClaimPort        = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 24
	usbdevfsReleasePort      = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 25
	usbdevfsGetCapabilities  = (iocRead << 30) | (4 << 16) | (usbdevfsMagic << 8) | 26
	usbdevfsDisconnectClaim  = (iocRead << 30) | (sizeDisconnectClaim << 16) | (usbdevfsMagic << 8) | 27
	usbdevfsAllocStreams     = (iocRead << 30) | (sizeStreamsHeader << 16) | (usbdevfsMagic << 8) | 28
	usbdevfsFreeStreams      = (iocRead << 30) | (sizeStreamsHeader << 16) | (usbdevfsMagic << 8) | 29
	usbdevfsDropPrivileges   = (iocWrite << 30) | (4 << 16) | (usbdevfsMagic << 8) | 30
	usbdevfsGetSpeed         = (iocNone << 30) | (usbdevfsMagic << 8) | 31
	usbdevfsConnInfoExNr     = uint32(32)
	usbdevfsForbidSuspend    = (iocNone << 30) | (usbdevfsMagic << 8) | 33
	usbdevfsAllowSuspend     = (iocNone << 30) | (usbdevfsMagic << 8) | 34
	usbdevfsWaitForResume    = (iocNone << 30) | (usbdevfsMagic << 8) | 35

	// USBDEVFS_URB_TYPE_* values.
	urbTypeISO       = uint8(0)
	urbTypeInterrupt = uint8(1)
	urbTypeControl   = uint8(2)
	urbTypeBulk      = uint8(3)

	// USBDEVFS_CAP_* flags. We mask out MMAP (0x20) and SUSPEND (0x100).
	capZeroPacket        = uint32(0x01)
	capBulkContinuation  = uint32(0x02)
	capNoPacketSizeLimit = uint32(0x04)
	capBulkScatterGather = uint32(0x08)
	capReapAfterDisconn  = uint32(0x10)
	capMmap              = uint32(0x20)
	capDropPrivileges    = uint32(0x40)
	capConnInfoEx        = uint32(0x80)
	capSuspend           = uint32(0x100)

	supportedCapsMask = capZeroPacket |
		capBulkContinuation |
		capNoPacketSizeLimit |
		capBulkScatterGather |
		capReapAfterDisconn |
		capDropPrivileges |
		capConnInfoEx

	// Linux enum usb_device_speed values.
	speedUnknown   = uint8(0)
	speedLow       = uint8(1)
	speedFull      = uint8(2)
	speedHigh      = uint8(3)
	speedSuper     = uint8(5)
	speedSuperPlus = uint8(6)

	// Safety limits matching Linux usbfs (drivers/usb/core/devio.c).
	maxControlTransferBytes = 64 * 1024
	maxURBBufferBytes       = 16 * 1024 * 1024
	maxInFlightBytesPerFD   = 64 * 1024 * 1024
	maxISOPackets           = 2048
	maxStreamEndpoints      = 32

	// Field offsets inside LP64 struct usbdevfs_urb.
	offURBType        = 0
	offURBEndpoint    = 1
	offURBStatus      = 4
	offURBFlags       = 8
	offURBBuffer      = 16
	offURBBufferLen   = 24
	offURBActualLen   = 28
	offURBStartFrame  = 32
	offURBNumPackets  = 36 // union with stream_id
	offURBErrorCount  = 40
	offURBSignr       = 44
	offURBUserContext = 48

	// Field offsets inside LP64 struct usbdevfs_ctrltransfer.
	offCtrlReqType = 0
	offCtrlReq     = 1
	offCtrlValue   = 2
	offCtrlIndex   = 4
	offCtrlLength  = 6
	offCtrlTimeout = 8
	offCtrlData    = 16

	// Field offsets inside LP64 struct usbdevfs_bulktransfer.
	offBulkEP      = 0
	offBulkLen     = 4
	offBulkTimeout = 8
	offBulkData    = 16

	// Field offsets inside LP64 struct usbdevfs_ioctl.
	offIoctlIfno = 0
	offIoctlCode = 4
	offIoctlData = 8
)

// usbMinor computes Linux drivers/usb/core/devio.c char minor for (busNum, devNum).
func usbMinor(busNum, devNum uint8) uint32 {
	if busNum == 0 || devNum == 0 {
		return 0
	}
	return uint32(busNum-1)*128 + uint32(devNum-1)
}

func isConnInfoExIoctl(cmd uint32) (uint32, bool) {
	dir := (cmd >> 30) & 0x3
	typ := (cmd >> 8) & 0xff
	nr := cmd & 0xff
	sz := (cmd >> 16) & 0x3fff
	if dir == iocRead && typ == usbdevfsMagic && nr == usbdevfsConnInfoExNr {
		return sz, true
	}
	return 0, false
}

func speedString(code uint8) string {
	switch code {
	case speedLow:
		return "1.5"
	case speedFull:
		return "12"
	case speedHigh:
		return "480"
	case speedSuper:
		return "5000"
	case speedSuperPlus:
		return "10000"
	default:
		return "unknown"
	}
}
