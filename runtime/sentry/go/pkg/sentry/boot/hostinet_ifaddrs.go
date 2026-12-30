//go:build linux || android

package boot

import (
	"slices"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/foundation/go/ifaddrs"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/sentry/inet"
)

// queryHostIfAddrs maps host network interfaces from foundation/go/ifaddrs
// into gVisor hostinet interface and address tables.
func queryHostIfAddrs() (map[int32]inet.Interface, map[int32][]inet.InterfaceAddr, error) {
	list, err := ifaddrs.List()
	if err != nil {
		return nil, nil, err
	}

	ifs := make(map[int32]inet.Interface, len(list))
	addrs := make(map[int32][]inet.InterfaceAddr, len(list))
	for _, item := range list {
		devType := uint16(unix.ARPHRD_ETHER)
		mtu := item.MTU
		addr := slices.Clone(item.HardwareAddr)
		if item.Flags&unix.IFF_LOOPBACK != 0 {
			devType = unix.ARPHRD_LOOPBACK
			if mtu == 0 {
				mtu = 65536
			}
			if len(addr) == 0 {
				addr = make([]byte, 6)
			}
		} else if mtu == 0 {
			mtu = 1500
		}
		ifs[item.Index] = inet.Interface{
			DeviceType: devType,
			Flags:      item.Flags,
			Name:       item.Name,
			Addr:       addr,
			MTU:        mtu,
		}
		for _, pfx := range item.Addrs {
			ip := pfx.Addr()
			family := uint8(unix.AF_INET6)
			if ip.Is4() {
				family = unix.AF_INET
			}
			addrs[item.Index] = append(addrs[item.Index], inet.InterfaceAddr{
				Family:    family,
				PrefixLen: uint8(pfx.Bits()),
				Addr:      ip.AsSlice(),
			})
		}
	}
	return ifs, addrs, nil
}
