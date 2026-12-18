//go:build (linux || android) && cgo

package boot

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
	"unsafe"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/inet"
)

// queryHostIfAddrs 复用 Bionic/glibc 的 getifaddrs() 枚举宿主网卡与地址。
// Android 11+ (targetSdk >= 30) 的 Bionic ifaddrs.cpp 会自动跳过被 SELinux
// 禁止的 RTM_GETLINK，改由无 bind() 的 RTM_GETADDR 返回所有可见网卡及 IP，
// 零额外 Android 权限且与内核真实 ifindex 一致。
func queryHostIfAddrs() (map[int32]inet.Interface, map[int32][]inet.InterfaceAddr, error) {
	var head *C.struct_ifaddrs
	if rc, err := C.getifaddrs(&head); rc != 0 {
		return nil, nil, fmt.Errorf("boot: getifaddrs: %w", err)
	}
	defer C.freeifaddrs(head)

	ifs := make(map[int32]inet.Interface)
	addrs := make(map[int32][]inet.InterfaceAddr)
	mtuSock, _ := unix.Socket(unix.AF_INET, unix.SOCK_DGRAM|unix.SOCK_CLOEXEC, 0)
	if mtuSock >= 0 {
		defer func() { _ = unix.Close(mtuSock) }()
	}

	for ifa := head; ifa != nil; ifa = ifa.ifa_next {
		if ifa.ifa_name == nil {
			continue
		}
		idx := int32(C.if_nametoindex(ifa.ifa_name))
		if idx <= 0 {
			continue
		}
		name := C.GoString(ifa.ifa_name)
		entry, ok := ifs[idx]
		if !ok {
			flags := uint32(ifa.ifa_flags)
			entry = newHostInterface(mtuSock, name, flags)
		}
		family := int(C.sa_family_of(ifa.ifa_addr))
		switch family {
		case unix.AF_PACKET:
			var mac [32]C.uint8_t
			if n := int(C.copy_ll_addr(ifa.ifa_addr, &mac[0], 32)); n > 0 {
				// SAFETY: copy_ll_addr bounds n <= 32, within the stack-allocated mac array.
				entry.Addr = C.GoBytes(unsafe.Pointer(&mac[0]), C.int(n))
			}
		case unix.AF_INET:
			addrs[idx] = append(addrs[idx], decodeIfAddrV4(ifa.ifa_addr, ifa.ifa_netmask))
		case unix.AF_INET6:
			addrs[idx] = append(addrs[idx], decodeIfAddrV6(ifa.ifa_addr, ifa.ifa_netmask))
		}
		ifs[idx] = entry
	}
	return ifs, addrs, nil
}

func newHostInterface(mtuSock int, name string, flags uint32) inet.Interface {
	devType := uint16(unix.ARPHRD_ETHER)
	defaultMTU := uint32(1500)
	var addr []byte
	if flags&unix.IFF_LOOPBACK != 0 {
		devType = unix.ARPHRD_LOOPBACK
		defaultMTU = 65536
		addr = make([]byte, 6)
	}
	mtu := defaultMTU
	if mtuSock >= 0 {
		if ifr, err := unix.NewIfreq(name); err == nil {
			if err := unix.IoctlIfreq(mtuSock, unix.SIOCGIFMTU, ifr); err == nil && ifr.Uint32() > 0 {
				mtu = ifr.Uint32()
			}
		}
	}
	return inet.Interface{
		DeviceType: devType,
		Flags:      flags,
		Name:       name,
		Addr:       addr,
		MTU:        mtu,
	}
}

func decodeIfAddrV4(addr, mask *C.struct_sockaddr) inet.InterfaceAddr {
	var raw [4]C.uint8_t
	C.copy_in_addr(addr, &raw[0])
	ip := []byte{byte(raw[0]), byte(raw[1]), byte(raw[2]), byte(raw[3])}
	prefixLen := uint8(32)
	if int(C.sa_family_of(mask)) == unix.AF_INET {
		var m [4]C.uint8_t
		C.copy_in_addr(mask, &m[0])
		prefixLen = uint8(bits.OnesCount8(uint8(m[0])) + bits.OnesCount8(uint8(m[1])) +
			bits.OnesCount8(uint8(m[2])) + bits.OnesCount8(uint8(m[3])))
	}
	return inet.InterfaceAddr{
		Family:    unix.AF_INET,
		PrefixLen: prefixLen,
		Addr:      ip,
	}
}

func decodeIfAddrV6(addr, mask *C.struct_sockaddr) inet.InterfaceAddr {
	var raw [16]C.uint8_t
	C.copy_in6_addr(addr, &raw[0])
	ip := make([]byte, 16)
	for i := range 16 {
		ip[i] = byte(raw[i])
	}
	prefixLen := uint8(128)
	if int(C.sa_family_of(mask)) == unix.AF_INET6 {
		var m [16]C.uint8_t
		C.copy_in6_addr(mask, &m[0])
		ones := 0
		for i := range 16 {
			ones += bits.OnesCount8(uint8(m[i]))
		}
		prefixLen = uint8(ones)
	}
	return inet.InterfaceAddr{
		Family:    unix.AF_INET6,
		PrefixLen: prefixLen,
		Addr:      ip,
	}
}
