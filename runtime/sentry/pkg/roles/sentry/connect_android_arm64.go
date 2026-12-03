//go:build android && arm64

package sentry

import (
	"fmt"
	"net/netip"
)

// Connect connects from the initial network namespace to address, "IP:port"
// with an IPv6 address in brackets, over network tcp or udp. The caller owns
// the returned FD.
func (s *Sentry) Connect(network, address string) (int, error) {
	remote, err := netip.ParseAddrPort(address)
	if err != nil {
		return -1, fmt.Errorf("sentry: 连接地址: %w", err)
	}
	runtime, err := s.current()
	if err != nil {
		return -1, err
	}
	return runtime.Connect(s.done, network, netip.AddrPortFrom(remote.Addr().Unmap(), remote.Port()))
}
