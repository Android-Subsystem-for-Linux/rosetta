//go:build (linux || android) && cgo

package ifaddrs

/*
#include <ifaddrs.h>
#include <linux/if_packet.h>
#include <net/if.h>
#include <netinet/in.h>
#include <stdint.h>
#include <string.h>
#include <sys/socket.h>

static int sa_family_of(const struct sockaddr *sa) {
	return sa ? (int)sa->sa_family : AF_UNSPEC;
}

static void copy_in_addr(const struct sockaddr *sa, uint8_t out[4]) {
	const struct sockaddr_in *sin = (const struct sockaddr_in *)sa;
	memcpy(out, &sin->sin_addr, 4);
}

static void copy_in6_addr(const struct sockaddr *sa, uint8_t out[16]) {
	const struct sockaddr_in6 *sin6 = (const struct sockaddr_in6 *)sa;
	memcpy(out, &sin6->sin6_addr, 16);
}

static int copy_ll_addr(const struct sockaddr *sa, uint8_t *out, int cap) {
	const struct sockaddr_ll *sll = (const struct sockaddr_ll *)sa;
	int n = sll->sll_halen;
	if (n <= 0 || n > cap) {
		return 0;
	}
	memcpy(out, sll->sll_addr, (size_t)n);
	return n;
}
*/
import "C"

import (
	"fmt"
	"math/bits"
	"net/netip"
	"unsafe"

	"golang.org/x/sys/unix"
)

// List returns visible host network interfaces and their IPv4/IPv6 prefixes via
// libc getifaddrs(3). On Android 11+ (targetSdk >= 30), Bionic's getifaddrs
// skips SELinux-blocked RTM_GETLINK and answers via unbound RTM_GETADDR.
func List() ([]Interface, error) {
	var head *C.struct_ifaddrs
	if rc, err := C.getifaddrs(&head); rc != 0 {
		return nil, fmt.Errorf("ifaddrs: getifaddrs: %w", err)
	}
	defer C.freeifaddrs(head)

	mtuSock, _ := unix.Socket(unix.AF_INET, unix.SOCK_DGRAM|unix.SOCK_CLOEXEC, 0)
	if mtuSock >= 0 {
		defer func() { _ = unix.Close(mtuSock) }()
	}

	var order []int32
	byIndex := make(map[int32]*Interface)
	for ifa := head; ifa != nil; ifa = ifa.ifa_next {
		if ifa.ifa_name == nil {
			continue
		}
		idx := int32(C.if_nametoindex(ifa.ifa_name))
		if idx <= 0 {
			continue
		}
		entry, ok := byIndex[idx]
		if !ok {
			name := C.GoString(ifa.ifa_name)
			entry = &Interface{
				Index: idx,
				Name:  name,
				Flags: uint32(ifa.ifa_flags),
				MTU:   queryInterfaceMTU(mtuSock, name),
			}
			byIndex[idx] = entry
			order = append(order, idx)
		}
		switch int(C.sa_family_of(ifa.ifa_addr)) {
		case unix.AF_PACKET:
			var mac [32]C.uint8_t
			if n := int(C.copy_ll_addr(ifa.ifa_addr, &mac[0], 32)); n > 0 {
				// SAFETY: copy_ll_addr bounds n <= 32, within the stack-allocated mac array.
				entry.HardwareAddr = C.GoBytes(unsafe.Pointer(&mac[0]), C.int(n))
			}
		case unix.AF_INET:
			entry.Addrs = append(entry.Addrs, decodePrefixV4(ifa.ifa_addr, ifa.ifa_netmask))
		case unix.AF_INET6:
			entry.Addrs = append(entry.Addrs, decodePrefixV6(ifa.ifa_addr, ifa.ifa_netmask))
		}
	}

	out := make([]Interface, 0, len(order))
	for _, idx := range order {
		out = append(out, *byIndex[idx])
	}
	return out, nil
}

func queryInterfaceMTU(mtuSock int, name string) uint32 {
	if mtuSock < 0 {
		return 0
	}
	ifr, err := unix.NewIfreq(name)
	if err != nil {
		return 0
	}
	if err := unix.IoctlIfreq(mtuSock, unix.SIOCGIFMTU, ifr); err != nil {
		return 0
	}
	return ifr.Uint32()
}

func decodePrefixV4(addr, mask *C.struct_sockaddr) netip.Prefix {
	var raw [4]C.uint8_t
	C.copy_in_addr(addr, &raw[0])
	ip := netip.AddrFrom4([4]byte{byte(raw[0]), byte(raw[1]), byte(raw[2]), byte(raw[3])})
	prefixLen := 32
	if int(C.sa_family_of(mask)) == unix.AF_INET {
		var m [4]C.uint8_t
		C.copy_in_addr(mask, &m[0])
		prefixLen = bits.OnesCount8(uint8(m[0])) + bits.OnesCount8(uint8(m[1])) +
			bits.OnesCount8(uint8(m[2])) + bits.OnesCount8(uint8(m[3]))
	}
	return netip.PrefixFrom(ip, prefixLen)
}

func decodePrefixV6(addr, mask *C.struct_sockaddr) netip.Prefix {
	var raw [16]C.uint8_t
	C.copy_in6_addr(addr, &raw[0])
	var ipBytes [16]byte
	for i := range 16 {
		ipBytes[i] = byte(raw[i])
	}
	prefixLen := 128
	if int(C.sa_family_of(mask)) == unix.AF_INET6 {
		var m [16]C.uint8_t
		C.copy_in6_addr(mask, &m[0])
		ones := 0
		for i := range 16 {
			ones += bits.OnesCount8(uint8(m[i]))
		}
		prefixLen = ones
	}
	return netip.PrefixFrom(netip.AddrFrom16(ipBytes), prefixLen)
}
