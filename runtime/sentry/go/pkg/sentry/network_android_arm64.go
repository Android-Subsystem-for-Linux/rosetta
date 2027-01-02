//go:build android && arm64

package sentry

import (
	"context"
	"fmt"
	"net/netip"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/netring"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/sentry/go/pkg/sentry/boot"
	"google.golang.org/protobuf/proto"
)

var emptyRingFDs = netring.RingFDs{MemFD: -1, TxEventFD: -1, RxEventFD: -1}

// networkChange is a change to the initial network namespace. A runtime
// configures the namespace between create and start, before the kernel
// exists, so the Sentry keeps the changes until launch applies them in order.
type networkChange struct {
	apply func(*boot.Runtime) error
	// fds are the netring FDs that apply hands to the runtime, or emptyRingFDs.
	fds netring.RingFDs
}

// AddNetworkInterface adds an Ethernet interface backed by a sealed memfd
// netring and bidirectional eventfds. The Sentry owns all three FDs from the call.
func (s *Sentry) AddNetworkInterface(
	ctx context.Context,
	encoded []byte,
	ringMemFD, txEventFD, rxEventFD int64,
) error {
	fds := netring.RingFDs{MemFD: int(ringMemFD), TxEventFD: int(txEventFD), RxEventFD: int(rxEventFD)}
	if err := ctx.Err(); err != nil {
		netring.CloseFDs(fds)
		return err
	}
	var config hostedpb.NetworkInterface
	if err := proto.Unmarshal(encoded, &config); err != nil {
		netring.CloseFDs(fds)
		return fmt.Errorf("sentry: 网卡配置: %w", err)
	}
	iface, err := boot.ParseNetworkInterface(&config)
	if err != nil {
		netring.CloseFDs(fds)
		return err
	}
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.AddNetworkInterface(iface, fds) },
		fds:   fds,
	})
}

func (s *Sentry) RemoveNetworkInterface(ctx context.Context, name string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.RemoveNetworkInterface(name) },
		fds:   emptyRingFDs,
	})
}

func (s *Sentry) AddRoute(ctx context.Context, encoded []byte) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	route, err := parseRoute(encoded)
	if err != nil {
		return err
	}
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.AddRoute(route) },
		fds:   emptyRingFDs,
	})
}

func (s *Sentry) RemoveRoute(ctx context.Context, encoded []byte) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	route, err := parseRoute(encoded)
	if err != nil {
		return err
	}
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.RemoveRoute(route) },
		fds:   emptyRingFDs,
	})
}

// Redirect forwards what the initial network namespace sends to guest over
// network, tcp or udp, to host on Android. Addresses are "IP:port".
func (s *Sentry) Redirect(ctx context.Context, network, guest, host string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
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
		fds:   emptyRingFDs,
	})
}

// Unredirect removes a previously configured redirect for network and guest.
func (s *Sentry) Unredirect(ctx context.Context, network, guest string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	from, err := netip.ParseAddrPort(guest)
	if err != nil {
		return fmt.Errorf("sentry: 取消转发的 guest 地址: %w", err)
	}
	from = netip.AddrPortFrom(from.Addr().Unmap(), from.Port())
	return s.changeNetwork(networkChange{
		apply: func(r *boot.Runtime) error { return r.Unredirect(network, from) },
		fds:   emptyRingFDs,
	})
}

func parseRoute(encoded []byte) (boot.Route, error) {
	var config hostedpb.Route
	if err := proto.Unmarshal(encoded, &config); err != nil {
		return boot.Route{}, fmt.Errorf("sentry: 路由: %w", err)
	}
	return boot.ParseRoute(&config)
}

// SetNetworkBinding 设置容器的 Android 多网络绑定状态；若内核尚未启动则先缓存，
// 由 launch 发布 runtime 时在同锁内生效，保持并发更新严格有序。
func (s *Sentry) SetNetworkBinding(pinned bool, handle int64) {
	binding := gateway.NetworkBindingFromHandle(pinned, handle)
	s.mu.Lock()
	s.networkBinding = binding
	if s.runtime != nil {
		s.runtime.SetNetworkBinding(binding)
	}
	s.mu.Unlock()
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
	runtime.SetNetworkBinding(s.networkBinding)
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
	netring.CloseFDs(c.fds)
}

func releaseNetwork(changes []networkChange) {
	for _, change := range changes {
		change.release()
	}
}
