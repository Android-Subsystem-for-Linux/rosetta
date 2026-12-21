//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"fmt"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/syserr"
)

// Linux Bluetooth UAPI constants from include/net/bluetooth/{bluetooth,hci_sock}.h.
const (
	btProtoL2CAP = 0
	// BTProtoHCI is Linux BTPROTO_HCI (include/net/bluetooth/bluetooth.h).
	BTProtoHCI    = 1
	btProtoRFCOMM = 3

	solHCI       = 0
	solL2CAP     = 6
	solRFCOMM    = 18
	solBluetooth = 274

	hciDevNone        = 0xffff
	hciChannelRaw     = 0
	hciChannelUser    = 1
	hciChannelMonitor = 2
	hciChannelControl = 3
	hciChannelLogging = 4

	sockAddrHCISize = 6
	sockAddrL2Size  = 14
	sockAddrRCSize  = 10
)

type sockAddrHCI struct {
	family  uint16
	dev     uint16
	channel uint16
}

func (s sockAddrHCI) toRawSockAddr() (*linux.RawSockAddr, uint32) {
	buf := make([]byte, sockAddrHCISize)
	binary.LittleEndian.PutUint16(buf[0:2], s.family)
	binary.LittleEndian.PutUint16(buf[2:4], s.dev)
	binary.LittleEndian.PutUint16(buf[4:6], s.channel)
	return linux.NewRawSockAddr(buf), sockAddrHCISize
}

type sockAddrL2 struct {
	family     uint16
	psm        uint16
	bdAddr     [6]byte
	cid        uint16
	bdAddrType uint8
}

func (s sockAddrL2) toRawSockAddr() (*linux.RawSockAddr, uint32) {
	buf := make([]byte, sockAddrL2Size)
	binary.LittleEndian.PutUint16(buf[0:2], s.family)
	binary.LittleEndian.PutUint16(buf[2:4], s.psm)
	copy(buf[4:10], s.bdAddr[:])
	binary.LittleEndian.PutUint16(buf[10:12], s.cid)
	buf[12] = s.bdAddrType
	return linux.NewRawSockAddr(buf), sockAddrL2Size
}

type sockAddrRC struct {
	family  uint16
	bdAddr  [6]byte
	channel uint8
}

func (s sockAddrRC) toRawSockAddr() (*linux.RawSockAddr, uint32) {
	buf := make([]byte, sockAddrRCSize)
	binary.LittleEndian.PutUint16(buf[0:2], s.family)
	copy(buf[2:8], s.bdAddr[:])
	buf[8] = s.channel
	return linux.NewRawSockAddr(buf), sockAddrRCSize
}

func formatBDAddrLower(addr [6]byte) string {
	return fmt.Sprintf("%02x:%02x:%02x:%02x:%02x:%02x",
		addr[5], addr[4], addr[3], addr[2], addr[1], addr[0])
}

func isZeroBDAddr(addr [6]byte) bool {
	return addr == [6]byte{}
}

func parseSockAddrHCI(b []byte) (sockAddrHCI, *syserr.Error) {
	var sa sockAddrHCI
	if len(b) < 4 {
		return sa, syserr.ErrInvalidArgument
	}
	sa.family = binary.LittleEndian.Uint16(b[0:2])
	if sa.family != linux.AF_BLUETOOTH {
		return sa, syserr.ErrAddressFamilyNotSupported
	}
	sa.dev = binary.LittleEndian.Uint16(b[2:4])
	if len(b) >= sockAddrHCISize {
		sa.channel = binary.LittleEndian.Uint16(b[4:6])
	}
	return sa, nil
}

func parseSockAddrL2(b []byte) (sockAddrL2, *syserr.Error) {
	var sa sockAddrL2
	if len(b) < 10 {
		return sa, syserr.ErrInvalidArgument
	}
	sa.family = binary.LittleEndian.Uint16(b[0:2])
	if sa.family != linux.AF_BLUETOOTH {
		return sa, syserr.ErrAddressFamilyNotSupported
	}
	sa.psm = binary.LittleEndian.Uint16(b[2:4])
	copy(sa.bdAddr[:], b[4:10])
	if len(b) >= 12 {
		sa.cid = binary.LittleEndian.Uint16(b[10:12])
	}
	if len(b) >= 13 {
		sa.bdAddrType = b[12]
	}
	return sa, nil
}

func parseSockAddrRC(b []byte) (sockAddrRC, *syserr.Error) {
	var sa sockAddrRC
	if len(b) < 9 {
		return sa, syserr.ErrInvalidArgument
	}
	sa.family = binary.LittleEndian.Uint16(b[0:2])
	if sa.family != linux.AF_BLUETOOTH {
		return sa, syserr.ErrAddressFamilyNotSupported
	}
	copy(sa.bdAddr[:], b[2:8])
	sa.channel = b[8]
	return sa, nil
}
