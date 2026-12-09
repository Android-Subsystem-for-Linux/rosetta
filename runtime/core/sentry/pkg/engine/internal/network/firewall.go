package network

import (
	"maps"
	"net"
	"net/netip"
	"slices"

	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/header"
	"gvisor.dev/gvisor/pkg/tcpip/stack"
)

// bridgeRules are the firewall rules of a bridge network, which the Linux
// driver programs with iptables.
type bridgeRules struct {
	// addresses are the bridge's addresses. Their subnets are masqueraded
	// when they leave through another interface if masquerade is set.
	addresses  []netip.Prefix
	masquerade bool
	// internal networks forward nothing. Others forward only to and from
	// eth0, which isolates the networks from each other.
	internal bool
}

// setFirewall chooses the families whose firewall the bridges program, which
// the daemon's iptables and ip6tables options select on Linux.
func (h *Host) setFirewall(ipv4, ipv6 bool) {
	h.mu.Lock()
	defer h.mu.Unlock()
	h.firewall = [2]bool{ipv4, ipv6}
}

// setRules sets the firewall rules of a bridge.
func (h *Host) setRules(bridge string, rules bridgeRules) {
	h.mu.Lock()
	defer h.mu.Unlock()
	if device, ok := h.bridges[bridge]; ok {
		device.rules = rules
		h.applyRulesLocked()
	}
}

// applyRulesLocked replaces the nat and filter tables of both families with
// the rules of every bridge. The chains accept what no rule decides, as the
// default policies of iptables do.
//
// The netstack runs the forward chain for packets to its own addresses on
// another interface, which Linux delivers through the input chain, so the
// chain first accepts the addresses of the bridges.
func (h *Host) applyRulesLocked() {
	tables := h.stack.IPTables()
	for _, family := range []struct {
		index    int
		ipv6     bool
		protocol tcpip.NetworkProtocolNumber
		empty    func() stack.IPHeaderFilter
	}{
		{0, false, header.IPv4ProtocolNumber, stack.EmptyFilter4},
		{1, true, header.IPv6ProtocolNumber, stack.EmptyFilter6},
	} {
		if !h.firewall[family.index] {
			continue
		}
		var postrouting, forward []stack.Rule
		names := slices.Sorted(maps.Keys(h.bridges))
		for _, name := range names {
			for _, address := range h.bridges[name].rules.addresses {
				addr := address.Addr()
				if addr.Is6() != family.ipv6 {
					continue
				}
				local := family.empty()
				local.Dst = addr
				local.DstMask = prefixMask(addr.BitLen(), addr.BitLen())
				forward = append(forward, stack.Rule{Filter: local, Target: &stack.AcceptTarget{NetworkProtocol: family.protocol}})
			}
		}
		for _, name := range names {
			rules := h.bridges[name].rules
			if rules.internal {
				in, out := family.empty(), family.empty()
				in.InputInterface, out.OutputInterface = name, name
				forward = append(forward,
					stack.Rule{Filter: in, Target: &stack.DropTarget{NetworkProtocol: family.protocol}},
					stack.Rule{Filter: out, Target: &stack.DropTarget{NetworkProtocol: family.protocol}})
				continue
			}
			isolate := family.empty()
			isolate.InputInterface = name
			isolate.OutputInterface, isolate.OutputInterfaceInvert = externalInterface, true
			forward = append(forward, stack.Rule{Filter: isolate, Target: &stack.DropTarget{NetworkProtocol: family.protocol}})
			if !rules.masquerade {
				continue
			}
			for _, address := range rules.addresses {
				addr := address.Addr()
				if addr.Is6() != family.ipv6 {
					continue
				}
				subnet := address.Masked()
				leave := family.empty()
				leave.Src = subnet.Addr()
				leave.SrcMask = prefixMask(subnet.Bits(), addr.BitLen())
				leave.OutputInterface, leave.OutputInterfaceInvert = name, true
				postrouting = append(postrouting, stack.Rule{Filter: leave, Target: &stack.MasqueradeTarget{NetworkProtocol: family.protocol}})
			}
		}
		tables.ReplaceTable(stack.NATID, buildTable(family.protocol, family.empty, natHooks, map[stack.Hook][]stack.Rule{stack.Postrouting: postrouting}), family.ipv6)
		tables.ReplaceTable(stack.FilterID, buildTable(family.protocol, family.empty, filterHooks, map[stack.Hook][]stack.Rule{stack.Forward: forward}), family.ipv6)
	}
}

var (
	natHooks    = []stack.Hook{stack.Prerouting, stack.Input, stack.Output, stack.Postrouting}
	filterHooks = []stack.Hook{stack.Input, stack.Forward, stack.Output}
)

// buildTable lays out the builtin chains of hooks in order, each with its rules
// followed by an accepting underflow, and ends the table with an error rule.
func buildTable(protocol tcpip.NetworkProtocolNumber, empty func() stack.IPHeaderFilter, hooks []stack.Hook, rules map[stack.Hook][]stack.Rule) stack.Table {
	var table stack.Table
	for hook := range table.BuiltinChains {
		table.BuiltinChains[hook] = stack.HookUnset
		table.Underflows[hook] = stack.HookUnset
	}
	for _, hook := range hooks {
		table.BuiltinChains[hook] = len(table.Rules)
		table.Rules = append(table.Rules, rules[hook]...)
		table.Underflows[hook] = len(table.Rules)
		table.Rules = append(table.Rules, stack.Rule{Filter: empty(), Target: &stack.AcceptTarget{NetworkProtocol: protocol}})
	}
	table.Rules = append(table.Rules, stack.Rule{Filter: empty(), Target: &stack.ErrorTarget{NetworkProtocol: protocol}})
	return table
}

func prefixMask(ones, bits int) netip.Addr {
	mask, _ := netip.AddrFromSlice(net.CIDRMask(ones, bits))
	return mask
}
