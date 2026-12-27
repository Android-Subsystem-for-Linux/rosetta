//go:build linux || android

// Package network is Docker networking for the engine. An app cannot create
// network namespaces, bridges or veth pairs in the kernel, so the engine runs
// a thin out-of-tree L2 switch fabric over sealed memfd netrings connected
// directly to a single external NAT gateway stack: same-bridge container
// traffic copies 64 KiB GSO super-frames directly between memfds with zero
// intermediate netstack hops, while external egress, ARP/NDP, DNS and published
// port proxies share the single gateway stack.
package network

import (
	"context"
	"fmt"
	"net/netip"
	"sync"
	"sync/atomic"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/gateway"
	"github.com/Android-Subsystem-for-Linux/rosetta/framework/netstack/netring"
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

type bridgeRuleState struct {
	masquerade bool
	internal   bool
}

type bridgePolicy struct {
	gatewayIPs map[netip.Addr]struct{}
	subnets    []netip.Prefix
	byNIC      map[tcpip.NICID]bridgeRuleState
	firewall   [2]bool
	ipBindings map[netip.Addr]gateway.NetworkBinding
}

func (p *bridgePolicy) bindingFor(guest netip.Addr) gateway.NetworkBinding {
	if p == nil || len(p.ipBindings) == 0 {
		return gateway.NetworkBinding{}
	}
	return p.ipBindings[guest.Unmap()]
}

func (p *bridgePolicy) classify(nic tcpip.NICID, _ netip.Addr, dst netip.Addr) gateway.Destination {
	dst = dst.Unmap()
	state, hasBridge := p.byNIC[nic]
	if dst == gateway.DNSv4 || dst == gateway.DNSv6 {
		if hasBridge && state.internal {
			return gateway.DestUnroutable
		}
		return gateway.DestLocal
	}
	if _, isGW := p.gatewayIPs[dst]; isGW {
		return gateway.DestLocal
	}
	for _, subnet := range p.subnets {
		if subnet.Contains(dst) {
			return gateway.DestUnroutable
		}
	}
	famIdx := 0
	if dst.Is6() {
		famIdx = 1
	}
	if hasBridge && (state.internal || (p.firewall[famIdx] && !state.masquerade)) {
		return gateway.DestUnroutable
	}
	if gateway.IsMartian(dst) {
		return gateway.DestUnroutable
	}
	return gateway.DestExternal
}

func (p *bridgePolicy) isStackTarget(ip netip.Addr) bool {
	ip = ip.Unmap()
	if ip == gateway.DNSv4 || ip == gateway.DNSv6 {
		return true
	}
	if _, isGW := p.gatewayIPs[ip]; isGW {
		return true
	}
	for _, subnet := range p.subnets {
		if subnet.Contains(ip) {
			return true
		}
	}
	return false
}

// Host is the engine's flattened network fabric and external gateway stack.
type Host struct {
	stack      *stack.Stack
	gateway    *gateway.Gateway
	containers Containers
	// ctx ends the proxies of published ports when the host closes.
	ctx     context.Context
	cancel  context.CancelFunc
	proxyWG sync.WaitGroup

	policy atomic.Pointer[bridgePolicy]

	mu                sync.Mutex
	closing           bool
	bridges           map[string]*virtualBridge
	ports             map[string]*fabricPort // by the name of either end (host or peer)
	firewall          [2]bool                // for IPv4 and IPv6, see setFirewall
	containerBindings map[string]gateway.NetworkBinding
	containerIfaces   map[string]map[string][]netip.Addr
}

// New creates the flattened engine network backed by a single gateway stack.
func New(containers Containers) (*Host, error) {
	gw, err := gateway.NewBridgeGateway()
	if err != nil {
		return nil, err
	}
	ctx, cancel := context.WithCancel(context.Background())
	h := &Host{
		stack:             gw.Stack(),
		gateway:           gw,
		containers:        containers,
		ctx:               ctx,
		cancel:            cancel,
		bridges:           make(map[string]*virtualBridge),
		ports:             make(map[string]*fabricPort),
		containerBindings: make(map[string]gateway.NetworkBinding),
		containerIfaces:   make(map[string]map[string][]netip.Addr),
	}
	h.refreshPolicyLocked()
	gw.SetPolicy(func(nic tcpip.NICID, src, dst netip.Addr) gateway.Destination {
		return h.policy.Load().classify(nic, src, dst)
	})
	gw.SetNetworkBinder(func(guest netip.Addr) gateway.NetworkBinding {
		return h.policy.Load().bindingFor(guest)
	})
	return h, nil
}

// Close closes the published ports, container fabric ports, bridges and gateway stack.
func (h *Host) Close() {
	h.mu.Lock()
	h.closing = true
	h.mu.Unlock()
	h.cancel()
	h.proxyWG.Wait()
	h.mu.Lock()
	ports := make([]*fabricPort, 0, len(h.ports)/2)
	seen := make(map[*fabricPort]struct{}, len(h.ports)/2)
	for _, p := range h.ports {
		if _, ok := seen[p]; !ok {
			seen[p] = struct{}{}
			p.beginStop()
			ports = append(ports, p)
		}
	}
	clear(h.ports)
	h.mu.Unlock()
	for _, p := range ports {
		p.finishStop()
	}
	h.gateway.Close()
}

func (h *Host) spawnProxy(proxies *sync.WaitGroup, fn func()) bool {
	h.mu.Lock()
	if h.closing {
		h.mu.Unlock()
		return false
	}
	h.proxyWG.Add(1)
	proxies.Add(1)
	h.mu.Unlock()
	go func() {
		defer h.proxyWG.Done()
		defer proxies.Done()
		fn()
	}()
	return true
}

func (h *Host) setFirewall(ipv4Enabled, ipv6Enabled bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.firewall = [2]bool{ipv4Enabled, ipv6Enabled}
	h.refreshPolicyLocked()
}

func (h *Host) setRules(bridge string, rules bridgeRules) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if vb, ok := h.bridges[bridge]; ok {
		vb.rules = rules
		vb.setGatewayConfig(rules.addresses, rules.internal)
		h.refreshPolicyLocked()
	}
}

func (h *Host) refreshPolicyLocked() {
	pol := &bridgePolicy{
		gatewayIPs: make(map[netip.Addr]struct{}, len(h.bridges)*2),
		subnets:    make([]netip.Prefix, 0, len(h.bridges)*2),
		byNIC:      make(map[tcpip.NICID]bridgeRuleState, len(h.bridges)),
		firewall:   h.firewall,
	}
	for _, vb := range h.bridges {
		pol.byNIC[vb.nic] = bridgeRuleState{
			masquerade: vb.rules.masquerade,
			internal:   vb.rules.internal,
		}
		for _, prefix := range vb.rules.addresses {
			pol.gatewayIPs[prefix.Addr().Unmap()] = struct{}{}
			pol.subnets = append(pol.subnets, prefix.Masked())
		}
	}
	if len(h.containerBindings) > 0 {
		pol.ipBindings = make(map[netip.Addr]gateway.NetworkBinding)
		for cid, binding := range h.containerBindings {
			if !binding.Pinned {
				continue
			}
			for _, addrs := range h.containerIfaces[cid] {
				for _, ip := range addrs {
					pol.ipBindings[ip] = binding
				}
			}
		}
	}
	h.policy.Store(pol)
}

// SetContainerNetworkBinding 更新单个 Docker 容器的 Android 多网络绑定，并回收其现有
// IP 对应的活跃 UDP/ICMP 映射，确保断网立即 fail-closed、重连立即热切换。
func (h *Host) SetContainerNetworkBinding(containerID string, binding gateway.NetworkBinding) {
	if !binding.Pinned {
		binding = gateway.NetworkBinding{}
	}
	h.mu.Lock()
	prev := h.containerBindings[containerID]
	if !binding.Pinned {
		delete(h.containerBindings, containerID)
	} else {
		h.containerBindings[containerID] = binding
	}
	changed := prev != binding
	var ips map[netip.Addr]struct{}
	if changed {
		ips = h.containerIPSetLocked(containerID)
		h.refreshPolicyLocked()
	}
	h.mu.Unlock()
	if changed && len(ips) > 0 {
		h.gateway.InvalidateBindings(func(guest netip.Addr) bool {
			_, ok := ips[guest.Unmap()]
			return ok
		})
	}
}

func (h *Host) containerBinding(containerID string) gateway.NetworkBinding {
	h.mu.Lock()
	defer h.mu.Unlock()
	return h.containerBindings[containerID]
}

func (h *Host) containerIPSetLocked(containerID string) map[netip.Addr]struct{} {
	ifaces := h.containerIfaces[containerID]
	if len(ifaces) == 0 {
		return nil
	}
	ips := make(map[netip.Addr]struct{}, len(ifaces)*2)
	for _, addrs := range ifaces {
		for _, ip := range addrs {
			ips[ip] = struct{}{}
		}
	}
	return ips
}

func (h *Host) recordContainerInterface(containerID, dstName string, addrs []netip.Addr) {
	h.mu.Lock()
	defer h.mu.Unlock()
	ifaces := h.containerIfaces[containerID]
	if ifaces == nil {
		ifaces = make(map[string][]netip.Addr)
		h.containerIfaces[containerID] = ifaces
	}
	ifaces[dstName] = addrs
	if h.containerBindings[containerID].Pinned {
		h.refreshPolicyLocked()
	}
}

func (h *Host) removeContainerInterface(containerID, dstName string) {
	h.mu.Lock()
	ifaces := h.containerIfaces[containerID]
	removed := ifaces[dstName]
	delete(ifaces, dstName)
	if len(ifaces) == 0 {
		delete(h.containerIfaces, containerID)
	}
	if len(removed) > 0 && h.containerBindings[containerID].Pinned {
		h.refreshPolicyLocked()
	}
	h.mu.Unlock()
	if len(removed) > 0 {
		set := make(map[netip.Addr]struct{}, len(removed))
		for _, ip := range removed {
			set[ip] = struct{}{}
		}
		h.gateway.InvalidateBindings(func(guest netip.Addr) bool {
			_, ok := set[guest.Unmap()]
			return ok
		})
	}
}

// addBridge creates a virtualBridge and attaches its logical gateway NIC to
// the single external gateway stack with promiscuous mode and spoofing enabled.
func (h *Host) addBridge(name string, mtu uint32, addresses []tcpip.ProtocolAddress) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if _, ok := h.bridges[name]; ok {
		return fmt.Errorf("network: bridge %s exists: %w", name, unix.EEXIST)
	}
	vb := newVirtualBridge(name, mtu)
	id := h.stack.NextNICID()
	if err := h.stack.CreateNICWithOptions(id, vb.gate, stack.NICOptions{Name: name, Kind: "bridge"}); err != nil {
		return fmt.Errorf("network: creating bridge %s: %v", name, err)
	}
	if err := h.stack.SetPromiscuousMode(id, true); err != nil {
		_ = h.stack.RemoveNIC(id)
		return fmt.Errorf("network: bridge %s promiscuous: %v", name, err)
	}
	if err := h.stack.SetSpoofing(id, true); err != nil {
		_ = h.stack.RemoveNIC(id)
		return fmt.Errorf("network: bridge %s spoofing: %v", name, err)
	}
	var prefixes []netip.Prefix
	for _, address := range addresses {
		if err := h.stack.AddProtocolAddress(id, address, stack.AddressProperties{}); err != nil {
			_ = h.stack.RemoveNIC(id)
			return fmt.Errorf("network: bridge %s address %s: %v", name, address.AddressWithPrefix, err)
		}
		h.stack.AddRoute(tcpip.Route{Destination: address.AddressWithPrefix.Masked(), NIC: id})
		prefixes = append(prefixes, address.AddressWithPrefix)
	}
	vb.nic = id
	vb.rules.addresses = prefixes
	vb.setGatewayConfig(prefixes, vb.rules.internal)
	h.bridges[name] = vb
	h.refreshPolicyLocked()
	return nil
}

// deleteBridge removes a bridge NIC and refreshes the dynamic gateway policy.
func (h *Host) deleteBridge(name string) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	vb, ok := h.bridges[name]
	if !ok {
		return fmt.Errorf("network: no bridge %s: %w", name, unix.ENODEV)
	}
	delete(h.bridges, name)
	h.refreshPolicyLocked()
	_ = h.stack.RemoveNIC(vb.nic)
	return nil
}

// addPair creates a netring pair attached to bridge; peer waits to move into a sandbox.
func (h *Host) addPair(bridge, host, peer string, mtu uint32) error {
	h.mu.Lock()
	defer h.mu.Unlock()
	if h.closing {
		return fmt.Errorf("network: host closing: %w", unix.ENODEV)
	}
	vb, ok := h.bridges[bridge]
	if !ok {
		return fmt.Errorf("network: no bridge %s: %w", bridge, unix.ENODEV)
	}
	for _, name := range []string{host, peer} {
		if _, ok := h.ports[name]; ok {
			return fmt.Errorf("network: link %s exists: %w", name, unix.EEXIST)
		}
	}
	ringPair, err := netring.NewPair(0)
	if err != nil {
		return fmt.Errorf("network: link pair %s: %w", host, err)
	}
	ch, err := netring.Open(ringPair.Host, netring.RoleHost)
	if err != nil {
		netring.CloseFDs(ringPair.Host)
		netring.CloseFDs(ringPair.Peer)
		return fmt.Errorf("network: open link %s: %w", host, err)
	}
	p := &fabricPort{
		host:    host,
		peer:    peer,
		bridge:  vb,
		mtu:     mtu,
		ch:      ch,
		peerFDs: ringPair.Peer,
	}
	vb.addPort(p)
	p.start()
	h.ports[host] = p
	h.ports[peer] = p
	return nil
}

// deletePair deletes the fabric port named name.
func (h *Host) deletePair(name string) error {
	h.mu.Lock()
	p, ok := h.ports[name]
	if !ok {
		h.mu.Unlock()
		return fmt.Errorf("network: no link %s: %w", name, unix.ENODEV)
	}
	delete(h.ports, p.host)
	delete(h.ports, p.peer)
	p.beginStop()
	h.mu.Unlock()
	p.finishStop()
	return nil
}

// forgetNeighbors drops resolved neighbor entries for addresses on bridge.
func (h *Host) forgetNeighbors(bridge string, addresses ...netip.Addr) {
	h.mu.Lock()
	defer h.mu.Unlock()
	vb, ok := h.bridges[bridge]
	if !ok {
		return
	}
	for _, address := range addresses {
		if !address.IsValid() {
			continue
		}
		protocol := ipv4.ProtocolNumber
		if address.Is6() {
			protocol = ipv6.ProtocolNumber
		}
		_ = h.stack.RemoveNeighbor(vb.nic, protocol, address)
	}
}

// peerLink returns duplicates of the peer end's three netring FDs for a Sentry.
func (h *Host) peerLink(peer string) (netring.RingFDs, uint32, error) {
	h.mu.Lock()
	defer h.mu.Unlock()
	p, ok := h.ports[peer]
	if !ok || p.peer != peer {
		return netring.RingFDs{MemFD: -1, TxEventFD: -1, RxEventFD: -1}, 0, fmt.Errorf("network: no link %s: %w", peer, unix.ENODEV)
	}
	fds, err := netring.DupFDs(p.peerFDs)
	if err != nil {
		return netring.RingFDs{MemFD: -1, TxEventFD: -1, RxEventFD: -1}, 0, fmt.Errorf("network: copying link %s: %w", peer, err)
	}
	return fds, p.mtu, nil
}
