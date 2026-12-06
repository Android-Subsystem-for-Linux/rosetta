package network

import (
	"context"
	"errors"
	"net"
	"net/netip"
	"slices"

	"github.com/containerd/log"
	"github.com/moby/moby/v2/daemon/libnetwork/driverapi"
	"github.com/moby/moby/v2/daemon/libnetwork/netlabel"
	"github.com/moby/moby/v2/daemon/libnetwork/netutils"
	"github.com/moby/moby/v2/daemon/libnetwork/portmapperapi"
	"github.com/moby/moby/v2/daemon/libnetwork/types"
)

// families are the address families that an endpoint publishes its ports
// for: those that it is the gateway of.
type families struct{ ipv4, ipv6 bool }

// connectivity reads the published and exposed ports from the options of a
// join, as the Linux driver does.
func connectivity(options map[string]any) ([]types.PortBinding, []types.TransportPort, error) {
	var bindings []types.PortBinding
	if value, ok := options[netlabel.PortMap]; ok {
		if bindings, ok = value.([]types.PortBinding); !ok {
			return nil, nil, types.InvalidParameterErrorf("invalid port mapping data in connectivity configuration: %v", value)
		}
	}
	var exposed []types.TransportPort
	if value, ok := options[netlabel.ExposedPorts]; ok {
		if exposed, ok = value.([]types.TransportPort); !ok {
			return nil, nil, types.InvalidParameterErrorf("invalid exposed ports data in connectivity configuration: %v", value)
		}
	}
	for _, binding := range bindings {
		if binding.Proto == types.SCTP {
			// An app cannot open SCTP sockets.
			return nil, nil, types.NotImplementedErrorf("bridge: publishing sctp ports is not supported")
		}
	}
	return bindings, exposed, nil
}

// ProgramExternalConnectivity publishes the ports of an endpoint for the
// address families that it is the gateway of and withdraws them for the
// others, as the Linux driver does with the userland proxy: when the endpoint
// is the IPv4 gateway and no endpoint is the IPv6 one, host IPv6 reaches the
// container too.
func (d *driver) ProgramExternalConnectivity(ctx context.Context, nid, eid, gw4, gw6 string) error {
	want := families{ipv4: gw4 == eid, ipv6: gw6 == eid || (gw6 == "" && gw4 == eid)}
	d.mu.Lock()
	defer d.mu.Unlock()
	n, err := d.network(nid)
	if err != nil {
		return err
	}
	endpoint, ok := n.endpoints[eid]
	if !ok {
		return driverapi.ErrNoEndpoint(eid)
	}
	if endpoint.families == want {
		return nil
	}
	drop := families{ipv4: endpoint.families.ipv4 && !want.ipv4, ipv6: endpoint.families.ipv6 && !want.ipv6}
	if err := d.unpublish(ctx, endpoint, drop); err != nil {
		return err
	}
	add := families{ipv4: want.ipv4 && !endpoint.families.ipv4, ipv6: want.ipv6 && !endpoint.families.ipv6}
	published, err := d.publish(ctx, n.config.requests(endpoint, add, want))
	if err != nil {
		return err
	}
	endpoint.ports = append(endpoint.ports, published...)
	endpoint.families = want
	return nil
}

// publish allocates the host ports of requests, giving the same port to
// requests that differ only in the host address, and starts their proxies.
func (d *driver) publish(ctx context.Context, requests []portmapperapi.PortBindingReq) (_ []portmapperapi.PortBinding, retErr error) {
	var published []portmapperapi.PortBinding
	defer func() {
		if retErr != nil {
			if err := d.unmap(ctx, published); err != nil {
				log.G(ctx).WithError(err).Warn("bridge: releasing port bindings after an error")
			}
		}
	}()
	for start := 0; start < len(requests); {
		end := start + 1
		for end < len(requests) && samePort(requests[start], requests[end]) {
			end++
		}
		bindings, err := d.mapper.MapPorts(ctx, requests[start:end])
		if err != nil {
			return nil, err
		}
		start = end
		first := len(published)
		published = append(published, bindings...)
		for i := first; i < len(published); i++ {
			binding := &published[i]
			socket := binding.BoundSocket
			binding.BoundSocket = nil
			if binding.StopProxy, err = d.host.startProxy(binding.PortBinding, socket); err != nil {
				return nil, err
			}
		}
	}
	return published, nil
}

// unpublish withdraws the published ports of an endpoint for the address
// families in drop.
func (d *driver) unpublish(ctx context.Context, endpoint *bridgeEndpoint, drop families) error {
	var dropped []portmapperapi.PortBinding
	endpoint.ports = slices.DeleteFunc(endpoint.ports, func(binding portmapperapi.PortBinding) bool {
		v4 := binding.HostIP.To4() != nil
		if (v4 && drop.ipv4) || (!v4 && drop.ipv6) {
			dropped = append(dropped, binding)
			return true
		}
		return false
	})
	endpoint.families.ipv4 = endpoint.families.ipv4 && !drop.ipv4
	endpoint.families.ipv6 = endpoint.families.ipv6 && !drop.ipv6
	return d.unmap(ctx, dropped)
}

// unmap stops the proxies of bindings and releases their host ports.
func (d *driver) unmap(ctx context.Context, bindings []portmapperapi.PortBinding) error {
	var errs []error
	for _, binding := range bindings {
		if binding.StopProxy != nil {
			errs = append(errs, binding.StopProxy())
		}
	}
	return errors.Join(append(errs, d.mapper.UnmapPorts(ctx, bindings))...)
}

// samePort reports whether two requests differ only in the host address, so
// they get the same host port.
func samePort(a, b portmapperapi.PortBindingReq) bool {
	return a.Port == b.Port && a.Proto == b.Proto && a.HostPort == b.HostPort && a.HostPortEnd == b.HostPortEnd
}

// requests expands the published ports of an endpoint into the requests for
// the address families in add, as the Linux driver's sortAndNormPBs does with
// the userland proxy: a port without a host address uses the network's
// default binding address, and the default 0.0.0.0 publishes on [::] as well.
// have are the families that the endpoint publishes for afterwards.
func (c *networkConfig) requests(endpoint *bridgeEndpoint, add, have families) []portmapperapi.PortBindingReq {
	defaultIP := c.DefaultBindingIP
	if !defaultIP.IsValid() {
		defaultIP = netip.IPv4Unspecified()
	}
	var requests []portmapperapi.PortBindingReq
	for _, binding := range endpoint.bindings {
		if binding.HostPortEnd == 0 {
			binding.HostPortEnd = binding.HostPort
		}
		hostIP, _ := netip.AddrFromSlice(binding.HostIP)
		hostIP = hostIP.Unmap()
		if add.ipv4 && endpoint.ipv4.IsValid() {
			address := hostIP
			if !address.IsValid() {
				address = defaultIP
			}
			if address.Is4() {
				requests = append(requests, request(binding, address, endpoint.ipv4))
			}
		}
		if add.ipv6 {
			// The proxy takes host IPv6 to a container without IPv6.
			container := endpoint.ipv6
			if !container.IsValid() && have.ipv4 {
				container = endpoint.ipv4
			}
			address := hostIP
			if !address.IsValid() {
				switch {
				case defaultIP == netip.IPv4Unspecified() && netutils.IsV6Listenable():
					address = netip.IPv6Unspecified()
				case defaultIP.Is6():
					address = defaultIP
				}
			}
			if container.IsValid() && address.Is6() {
				requests = append(requests, request(binding, address, container))
			}
		}
	}
	slices.SortFunc(requests, portmapperapi.PortBindingReq.Compare)
	return requests
}

func request(binding types.PortBinding, hostIP, container netip.Addr) portmapperapi.PortBindingReq {
	binding.HostIP = net.IP(hostIP.AsSlice())
	binding.IP = net.IP(container.AsSlice())
	return portmapperapi.PortBindingReq{PortBinding: binding, Mapper: "nat"}
}
