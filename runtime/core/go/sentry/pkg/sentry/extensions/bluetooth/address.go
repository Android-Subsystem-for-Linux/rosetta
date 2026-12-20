//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"fmt"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/syserr"
)

func formatBDAddrLower(addr [6]byte) string {
	return fmt.Sprintf("%02x:%02x:%02x:%02x:%02x:%02x",
		addr[5], addr[4], addr[3], addr[2], addr[1], addr[0])
}

func isZeroBDAddr(addr [6]byte) bool {
	return addr == [6]byte{}
}

func parseSockAddrHCI(b []byte) (linux.SockAddrHCI, *syserr.Error) {
	var sa linux.SockAddrHCI
	if len(b) < 4 {
		return sa, syserr.ErrInvalidArgument
	}
	sa.Family = binary.LittleEndian.Uint16(b[0:2])
	if sa.Family != linux.AF_BLUETOOTH {
		return sa, syserr.ErrAddressFamilyNotSupported
	}
	sa.Dev = binary.LittleEndian.Uint16(b[2:4])
	if len(b) >= linux.SockAddrHCISize {
		sa.Channel = binary.LittleEndian.Uint16(b[4:6])
	}
	return sa, nil
}

func parseSockAddrL2(b []byte) (linux.SockAddrL2, *syserr.Error) {
	var sa linux.SockAddrL2
	if len(b) < 10 {
		return sa, syserr.ErrInvalidArgument
	}
	sa.Family = binary.LittleEndian.Uint16(b[0:2])
	if sa.Family != linux.AF_BLUETOOTH {
		return sa, syserr.ErrAddressFamilyNotSupported
	}
	sa.PSM = binary.LittleEndian.Uint16(b[2:4])
	copy(sa.BDAddr[:], b[4:10])
	if len(b) >= 12 {
		sa.CID = binary.LittleEndian.Uint16(b[10:12])
	}
	if len(b) >= 13 {
		sa.BDAddrType = b[12]
	}
	return sa, nil
}

func parseSockAddrRC(b []byte) (linux.SockAddrRC, *syserr.Error) {
	var sa linux.SockAddrRC
	if len(b) < 9 {
		return sa, syserr.ErrInvalidArgument
	}
	sa.Family = binary.LittleEndian.Uint16(b[0:2])
	if sa.Family != linux.AF_BLUETOOTH {
		return sa, syserr.ErrAddressFamilyNotSupported
	}
	copy(sa.BDAddr[:], b[2:8])
	sa.Channel = b[8]
	return sa, nil
}
