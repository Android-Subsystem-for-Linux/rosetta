//go:build linux || android

package bluetooth

import (
	"encoding/binary"
	"encoding/hex"
	"fmt"
	"strings"

	bluetoothpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/asl/bluetooth"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/syserr"
)

const (
	// Standard Bluetooth SIG 128-bit Base UUID suffix: -0000-1000-8000-00805F9B34FB.
	btBaseUUIDSuffix = "-0000-1000-8000-00805f9b34fb"

	// Standard Serial Port Profile (SPP) UUID.
	sppUUID = "00001101-0000-1000-8000-00805f9b34fb"
)

// parseBDAddr converts canonical "AA:BB:CC:DD:EE:FF" to Linux kernel bdaddr_t
// (little-endian wire order: byte[0] is the last octet FF).
func parseBDAddr(s string) ([6]byte, bool) {
	var out [6]byte
	parts := strings.Split(strings.TrimSpace(s), ":")
	if len(parts) != 6 {
		return out, false
	}
	for i := range 6 {
		if len(parts[i]) != 2 {
			return out, false
		}
		b, err := hex.DecodeString(parts[i])
		if err != nil || len(b) != 1 {
			return out, false
		}
		out[5-i] = b[0]
	}
	return out, true
}

// formatBDAddr formats Linux kernel bdaddr_t (little-endian wire order) as
// canonical uppercase "AA:BB:CC:DD:EE:FF" for Android BluetoothAdapter APIs.
func formatBDAddr(addr [6]byte) string {
	return fmt.Sprintf("%02X:%02X:%02X:%02X:%02X:%02X",
		addr[5], addr[4], addr[3], addr[2], addr[1], addr[0])
}

func formatBDAddrLower(addr [6]byte) string {
	return fmt.Sprintf("%02x:%02x:%02x:%02x:%02x:%02x",
		addr[5], addr[4], addr[3], addr[2], addr[1], addr[0])
}

func isZeroBDAddr(addr [6]byte) bool {
	return addr == [6]byte{}
}

func addrTypeToProto(t uint8) bluetoothpb.AddressType {
	switch t {
	case linux.BDADDR_LE_PUBLIC:
		return bluetoothpb.AddressType_ADDRESS_TYPE_LE_PUBLIC
	case linux.BDADDR_LE_RANDOM:
		return bluetoothpb.AddressType_ADDRESS_TYPE_LE_RANDOM
	default:
		return bluetoothpb.AddressType_ADDRESS_TYPE_BREDR
	}
}

func addrTypeFromProto(t bluetoothpb.AddressType) uint8 {
	switch t {
	case bluetoothpb.AddressType_ADDRESS_TYPE_LE_PUBLIC:
		return linux.BDADDR_LE_PUBLIC
	case bluetoothpb.AddressType_ADDRESS_TYPE_LE_RANDOM:
		return linux.BDADDR_LE_RANDOM
	default:
		return linux.BDADDR_BREDR
	}
}

func peerBDAddrTypeDefault(t uint8) uint8 {
	if t == linux.BDADDR_BREDR {
		return linux.BDADDR_LE_PUBLIC
	}
	return t
}

func normalizeUUID(s string) string {
	low := strings.ToLower(strings.TrimSpace(s))
	if len(low) == 4 {
		return "0000" + low + btBaseUUIDSuffix
	}
	if len(low) == 8 {
		return low + btBaseUUIDSuffix
	}
	return low
}

// uuidToATTBytes encodes a UUID string into ATT little-endian wire bytes
// (2 bytes for Bluetooth SIG 16-bit UUIDs, 16 bytes for custom 128-bit UUIDs).
func uuidToATTBytes(s string) ([]byte, bool) {
	norm := normalizeUUID(s)
	if u16, ok := uuidToShort16(norm); ok {
		var b [2]byte
		binary.LittleEndian.PutUint16(b[:], u16)
		return b[:], true
	}
	be, ok := uuidToBigEndian16(norm)
	if !ok {
		return nil, false
	}
	le := make([]byte, 16)
	for i := range 16 {
		le[i] = be[15-i]
	}
	return le, true
}

// uuidFromATTBytes decodes 2-byte or 16-byte ATT little-endian UUID bytes to
// canonical lowercase 128-bit UUID string.
func uuidFromATTBytes(b []byte) (string, bool) {
	switch len(b) {
	case 2:
		u16 := binary.LittleEndian.Uint16(b)
		return fmt.Sprintf("0000%04x%s", u16, btBaseUUIDSuffix), true
	case 16:
		var be [16]byte
		for i := range 16 {
			be[i] = b[15-i]
		}
		return formatBigEndianUUID(be), true
	default:
		return "", false
	}
}

func uuidToShort16(norm string) (uint16, bool) {
	if len(norm) != 36 || !strings.HasPrefix(norm, "0000") || !strings.HasSuffix(norm, btBaseUUIDSuffix) {
		return 0, false
	}
	raw, err := hex.DecodeString(norm[4:8])
	if err != nil || len(raw) != 2 {
		return 0, false
	}
	return binary.BigEndian.Uint16(raw), true
}

func uuidToBigEndian16(norm string) ([16]byte, bool) {
	var out [16]byte
	stripped := strings.ReplaceAll(norm, "-", "")
	if len(stripped) != 32 {
		return out, false
	}
	raw, err := hex.DecodeString(stripped)
	if err != nil || len(raw) != 16 {
		return out, false
	}
	copy(out[:], raw)
	return out, true
}

func formatBigEndianUUID(be [16]byte) string {
	return fmt.Sprintf("%08x-%04x-%04x-%04x-%012x",
		binary.BigEndian.Uint32(be[0:4]),
		binary.BigEndian.Uint16(be[4:6]),
		binary.BigEndian.Uint16(be[6:8]),
		binary.BigEndian.Uint16(be[8:10]),
		be[10:16],
	)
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
