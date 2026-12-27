//go:build linux || android

package gateway

import (
	"bytes"
	"encoding/binary"
	"net/netip"
	"runtime"
	"strconv"
	"unsafe"

	"golang.org/x/sys/unix"
)

const sockaddrStorageSize = 128 // Linux struct sockaddr_storage = 128 字节

func parseSockaddrRaw(raw []byte, family int) (netip.Addr, uint16, bool) {
	switch family {
	case unix.AF_INET:
		if len(raw) < 16 || binary.NativeEndian.Uint16(raw[0:2]) != unix.AF_INET {
			return netip.Addr{}, 0, false
		}
		return netip.AddrFrom4([4]byte(raw[4:8])), binary.BigEndian.Uint16(raw[2:4]), true
	case unix.AF_INET6:
		// Linux 接受 24 字节 SIN6_LEN_RFC2133（无 sin6_scope_id）与完整 28 字节 sockaddr_in6。
		if len(raw) < 24 || binary.NativeEndian.Uint16(raw[0:2]) != unix.AF_INET6 {
			return netip.Addr{}, 0, false
		}
		addr := netip.AddrFrom16([16]byte(raw[8:24]))
		if addr.Is4In6() {
			addr = addr.Unmap()
		}
		return addr, binary.BigEndian.Uint16(raw[2:4]), true
	default:
		return netip.Addr{}, 0, false
	}
}

func patchSockaddr(raw []byte, family int, ip netip.Addr, port uint16, clearScope bool) []byte {
	if family == unix.AF_INET {
		out := bytes.Clone(raw[:16])
		binary.BigEndian.PutUint16(out[2:4], port)
		a4 := ip.As4()
		copy(out[4:8], a4[:])
		return out
	}
	out := bytes.Clone(raw[:min(len(raw), 28)])
	binary.BigEndian.PutUint16(out[2:4], port)
	a16 := ip.As16()
	copy(out[8:24], a16[:])
	if clearScope && len(out) >= 28 {
		clear(out[24:28])
	}
	return out
}

func decodeSockaddr(raw []byte) (netip.AddrPort, bool) {
	if len(raw) < 2 {
		return netip.AddrPort{}, false
	}
	family := int(binary.NativeEndian.Uint16(raw[0:2]))
	addr, port, ok := parseSockaddrRaw(raw, family)
	if !ok {
		return netip.AddrPort{}, false
	}
	if family == unix.AF_INET6 && len(raw) >= 28 && addr.Is6() && addr.IsLinkLocalUnicast() {
		if scopeID := binary.NativeEndian.Uint32(raw[24:28]); scopeID != 0 {
			addr = addr.WithZone(strconv.FormatUint(uint64(scopeID), 10))
		}
	}
	return netip.AddrPortFrom(addr, port), true
}

func encodeSockaddr(dst *[sockaddrStorageSize]byte, to netip.AddrPort) uint32 {
	if to.Addr().Is4() {
		clear(dst[:16])
		binary.NativeEndian.PutUint16(dst[0:2], unix.AF_INET)
		binary.BigEndian.PutUint16(dst[2:4], to.Port())
		addr := to.Addr().As4()
		copy(dst[4:8], addr[:])
		return 16
	}
	clear(dst[:28])
	binary.NativeEndian.PutUint16(dst[0:2], unix.AF_INET6)
	binary.BigEndian.PutUint16(dst[2:4], to.Port())
	addr := to.Addr().As16()
	copy(dst[8:24], addr[:])
	return 28
}

func sendtoRaw(fd int, message []byte, to netip.AddrPort) error {
	var raw [sockaddrStorageSize]byte
	addrLen := encodeSockaddr(&raw, to)
	var dataPtr uintptr
	if len(message) > 0 {
		dataPtr = uintptr(unsafe.Pointer(&message[0]))
	}
	// SAFETY: `message` and stack-allocated `raw` stay live via runtime.KeepAlive until
	// SYS_SENDTO returns; addrLen is strictly bounded by sockaddrStorageSize (16 or 28 bytes).
	_, _, errno := unix.RawSyscall6(
		unix.SYS_SENDTO,
		uintptr(fd),
		dataPtr,
		uintptr(len(message)),
		unix.MSG_DONTWAIT,
		uintptr(unsafe.Pointer(&raw[0])),
		uintptr(addrLen),
	)
	runtime.KeepAlive(message)
	runtime.KeepAlive(&raw)
	if errno != 0 {
		return errno
	}
	return nil
}
