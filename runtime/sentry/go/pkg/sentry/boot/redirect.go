//go:build linux || android

package boot

import (
	"fmt"
	"net/netip"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"gvisor.dev/gvisor/pkg/tcpip"
)

type redirectKey struct {
	network string
	guest   netip.AddrPort
}

// Redirect forwards what the initial network namespace sends to guest over
// network, tcp or udp, to host on Android, as a DNAT rule in the namespace to
// a service of the host does. It replaces the redirect of the same network
// and guest address.
func (r *Runtime) Redirect(network string, guest, host netip.AddrPort) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() || r.Kernel == nil {
		return fmt.Errorf("boot: 容器 %q 已关闭", r.ID)
	}
	key := redirectKey{network: network, guest: guest}
	s, err := r.rootStack()
	if err != nil {
		return err
	}
	if old := r.redirects[key]; old != nil {
		// The new listener takes the address.
		old.Close()
		delete(r.redirects, key)
	}
	address := tcpip.FullAddress{Addr: guest.Addr(), Port: guest.Port()}
	redirect, err := gateway.NewRedirect(s, network, address, protocolOf(guest.Addr()), host)
	if err != nil {
		return fmt.Errorf("boot: 容器 %q 转发 %s %v 到 %v: %w", r.ID, network, guest, host, err)
	}
	if r.redirects == nil {
		r.redirects = make(map[redirectKey]*gateway.Redirect)
	}
	r.redirects[key] = redirect
	return nil
}

// Unredirect removes the active redirect for network and guest if present.
func (r *Runtime) Unredirect(network string, guest netip.AddrPort) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.closed.Load() || r.Kernel == nil {
		return fmt.Errorf("boot: 容器 %q 已关闭", r.ID)
	}
	if _, err := r.rootStack(); err != nil {
		return err
	}
	key := redirectKey{network: network, guest: guest}
	if old := r.redirects[key]; old != nil {
		old.Close()
		delete(r.redirects, key)
	}
	return nil
}

func (r *Runtime) removeRedirectsLocked() {
	for key, redirect := range r.redirects {
		redirect.Close()
		delete(r.redirects, key)
	}
}
