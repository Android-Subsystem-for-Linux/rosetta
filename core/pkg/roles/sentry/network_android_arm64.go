//go:build android && arm64

package sentry

import (
	"fmt"
	"net/netip"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/core/api/rosetta/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/boot"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

// networkChange is a change to the initial network namespace. A runtime
// configures the namespace between create and start, before the kernel
// exists, so the Sentry keeps the changes until launch applies them in order.
type networkChange struct {
	apply func(*boot.Runtime) error
	// link is the FD that apply hands to the runtime, or -1.
	link int
}

// AddNetworkInterface adds an Ethernet interface on link, one end of a
// SOCK_DGRAM socket pair. The Sentry owns link from the call.
func (s *Sentry) AddNetworkInterface(encoded []byte, link int64) error {
	fd := int(link)
	var config hostedpb.NetworkInterface
	if err := proto.Unmarshal(encoded, &config); err != nil {
		_ = unix.Close(fd)
		return fmt.Errorf("sentry: 网卡配置: %w", err)
	}
	iface, err := boot.ParseNetworkInterface(&config)
	if err != nil {
		_ = unix.Close(fd)
		return err
	}
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.AddNetworkInterface(iface, fd) },
		link:  fd,
	})
}

func (s *Sentry) RemoveNetworkInterface(name string) error {
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.RemoveNetworkInterface(name) },
		link:  -1,
	})
}

func (s *Sentry) AddRoute(encoded []byte) error {
	route, err := parseRoute(encoded)
	if err != nil {
		return err
	}
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.AddRoute(route) },
		link:  -1,
	})
}

func (s *Sentry) RemoveRoute(encoded []byte) error {
	route, err := parseRoute(encoded)
	if err != nil {
		return err
	}
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.RemoveRoute(route) },
		link:  -1,
	})
}

// Redirect forwards what the initial network namespace sends to guest over
// network, tcp or udp, to host on Android. Addresses are "IP:port".
func (s *Sentry) Redirect(network, guest, host string) error {
	from, err := netip.ParseAddrPort(guest)
	if err != nil {
		return fmt.Errorf("sentry: 转发的 guest 地址: %w", err)
	}
	to, err := netip.ParseAddrPort(host)
	if err != nil {
		return fmt.Errorf("sentry: 转发的 Android 地址: %w", err)
	}
	from = netip.AddrPortFrom(from.Addr().Unmap(), from.Port())
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.Redirect(network, from, to) },
		link:  -1,
	})
}

func parseRoute(encoded []byte) (boot.Route, error) {
	var config hostedpb.Route
	if err := proto.Unmarshal(encoded, &config); err != nil {
		return boot.Route{}, fmt.Errorf("sentry: 路由: %w", err)
	}
	return boot.ParseRoute(&config)
}

// changeNetwork applies change to the running kernel, or keeps it for launch.
func (s *Sentry) changeNetwork(change networkChange) error {
	s.mu.Lock()
	if s.stopping {
		s.mu.Unlock()
		change.release()
		return fmt.Errorf("sentry: 容器已停止")
	}
	runtime := s.runtime
	if runtime == nil {
		s.network = append(s.network, change)
		s.mu.Unlock()
		return nil
	}
	s.mu.Unlock()
	return change.apply(runtime)
}

// applyNetworkLocked applies the kept changes to a kernel that has not
// started init. After a failure the remaining links are closed.
func (s *Sentry) applyNetworkLocked(runtime *boot.Runtime) error {
	changes := s.network
	s.network = nil
	for i, change := range changes {
		if err := change.apply(runtime); err != nil {
			releaseNetwork(changes[i+1:])
			return err
		}
	}
	return nil
}

func (c networkChange) release() {
	if c.link >= 0 {
		_ = unix.Close(c.link)
	}
}

func releaseNetwork(changes []networkChange) {
	for _, change := range changes {
		change.release()
	}
}
