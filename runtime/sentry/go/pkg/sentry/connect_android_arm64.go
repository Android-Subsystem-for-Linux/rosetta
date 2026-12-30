//go:build android && arm64

package sentry

import (
	"context"
	"fmt"
	"net/netip"

	"golang.org/x/sys/unix"
)

// Connect connects from the initial network namespace to address, "IP:port"
// with an IPv6 address in brackets, over network tcp or udp. The caller owns
// the returned FD.
func (s *Sentry) Connect(ctx context.Context, network, address string) (int64, error) {
	if err := ctx.Err(); err != nil {
		return -1, err
	}
	remote, err := netip.ParseAddrPort(address)
	if err != nil {
		return -1, fmt.Errorf("sentry: 连接地址: %w", err)
	}
	runtime, err := s.current()
	if err != nil {
		return -1, err
	}
	callCtx, cancel := s.callContext(ctx)
	defer cancel()
	fd, err := runtime.Connect(callCtx, network, netip.AddrPortFrom(remote.Addr().Unmap(), remote.Port()))
	if err != nil {
		return -1, s.wrapCallErr(ctx, err)
	}
	if ctx.Err() != nil {
		_ = unix.Close(fd)
		return -1, ctx.Err()
	}
	return int64(fd), nil
}
