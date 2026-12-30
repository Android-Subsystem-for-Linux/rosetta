//go:build linux || android

// Package ifaddrs enumerates host network interfaces and addresses via libc
// getifaddrs(3), preserving Bionic's Android 11+ SELinux-compatible RTM_GETADDR
// fallback without requiring extra permissions.
package ifaddrs

import "net/netip"

// Interface describes one host network interface returned by getifaddrs(3).
type Interface struct {
	Index        int32
	Name         string
	Flags        uint32
	MTU          uint32
	HardwareAddr []byte
	Addrs        []netip.Prefix
}
