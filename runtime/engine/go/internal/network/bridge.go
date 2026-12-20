package network

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"net"
	"net/netip"
	"slices"
	"strconv"
	"sync"

	"github.com/containerd/log"
	"github.com/moby/moby/v2/daemon/libnetwork/config"
	"github.com/moby/moby/v2/daemon/libnetwork/datastore"
	"github.com/moby/moby/v2/daemon/libnetwork/driverapi"
	"github.com/moby/moby/v2/daemon/libnetwork/drivers/bridge"
	"github.com/moby/moby/v2/daemon/libnetwork/netlabel"
	"github.com/moby/moby/v2/daemon/libnetwork/netutils"
	"github.com/moby/moby/v2/daemon/libnetwork/portmapperapi"
	"github.com/moby/moby/v2/daemon/libnetwork/portmappers/nat"
	"github.com/moby/moby/v2/daemon/libnetwork/scope"
	"github.com/moby/moby/v2/daemon/libnetwork/types"
	"gvisor.dev/gvisor/pkg/tcpip"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv4"
	"gvisor.dev/gvisor/pkg/tcpip/network/ipv6"
)

const (
	vethPrefix = "veth"
	// vethLen is the length of a link name, as in the Linux driver.
	vethLen                    = len(vethPrefix) + 7
	defaultContainerVethPrefix = "eth"
	defaultMTU                 = 1500
)

// driver is libnetwork's bridge driver on the engine's network. It follows
// the Linux driver: the same options, addresses and interface names, NAT to
// eth0 and isolation between networks. Options that need what the netstack
// does not have, such as filtering inside a bridge for enable_icc=false, or
// routing without NAT, fail as not implemented.
type driver struct {
	host  *Host
	store *datastore.Store
	// mapper allocates the published ports on Android, with the sockets that
	// hold them for the proxies.
	mapper nat.PortMapper

	mu       sync.Mutex
	networks map[string]*bridgeNetwork
}

type bridgeNetwork struct {
	config    *networkConfig
	endpoints map[string]*bridgeEndpoint // protected by driver.mu
}

type bridgeEndpoint struct {
	host, peer string
	mac        net.HardwareAddr
	ipv4, ipv6 netip.Addr

	// bindings and exposed are the ports of the sandbox that joined.
	bindings []types.PortBinding
	exposed  []types.TransportPort
	// ports are the published ports, for families.
	ports    []portmapperapi.PortBinding
	families families
}

// RegisterDrivers registers the bridge driver, restoring the networks that
// the store keeps from the previous start. It implements
// libnetwork.RegisterDrivers.
func (h *Host) RegisterDrivers(r driverapi.Registerer, cfg *config.Config, store *datastore.Store) error {
	h.setFirewall(cfg.BridgeConfig.EnableIPTables, cfg.BridgeConfig.EnableIP6Tables)
	d := &driver{host: h, store: store, mapper: nat.NewPortMapper(nat.Config{}), networks: make(map[string]*bridgeNetwork)}
	if err := d.restore(); err != nil {
		return err
	}
	return r.RegisterDriver(bridge.NetworkType, d, driverapi.Capability{DataScope: scope.Local, ConnectivityScope: scope.Local})
}

func (d *driver) restore() error {
	objects, err := d.store.List(&networkConfig{})
	if errors.Is(err, datastore.ErrKeyNotFound) {
		return nil
	}
	if err != nil {
		return fmt.Errorf("bridge: listing the stored networks: %w", err)
	}
	for _, object := range objects {
		config := object.(*networkConfig)
		if err := d.createNetwork(config); err != nil {
			log.L.WithError(err).WithField("network", config.ID).Warn("bridge: restoring a network")
		}
	}
	return nil
}

func (d *driver) CreateNetwork(_ context.Context, id string, options map[string]any, _ driverapi.NetworkInfo, ipV4Data, ipV6Data []driverapi.IPAMData) error {
	config, err := parseNetworkOptions(id, options)
	if err != nil {
		return err
	}
	if err := config.processIPAM(ipV4Data, ipV6Data); err != nil {
		return err
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	if _, ok := d.networks[id]; ok {
		return types.ForbiddenErrorf("network %s exists", id)
	}
	for _, other := range d.networks {
		if err := other.config.conflicts(config); err != nil {
			return types.ForbiddenErrorf("cannot create network %s (%s): conflicts with network %s (%s): %v",
				config.ID, config.BridgeName, other.config.ID, other.config.BridgeName, err)
		}
	}
	if err := d.createNetworkLocked(config); err != nil {
		return err
	}
	if err := d.store.PutObjectAtomic(config); err != nil {
		return errors.Join(fmt.Errorf("bridge: storing network %s: %w", id, err), d.deleteNetworkLocked(id))
	}
	return nil
}

func (d *driver) createNetwork(config *networkConfig) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.createNetworkLocked(config)
}

func (d *driver) createNetworkLocked(config *networkConfig) error {
	var addresses []tcpip.ProtocolAddress
	rules := bridgeRules{masquerade: config.EnableIPMasquerade, internal: config.Internal}
	for _, prefix := range []netip.Prefix{config.AddressIPv4, config.AddressIPv6} {
		if !prefix.IsValid() {
			continue
		}
		address := tcpip.ProtocolAddress{
			Protocol:          ipv4.ProtocolNumber,
			AddressWithPrefix: prefix,
		}
		if prefix.Addr().Is6() {
			address.Protocol = ipv6.ProtocolNumber
		}
		addresses = append(addresses, address)
		rules.addresses = append(rules.addresses, prefix)
	}
	if err := d.host.addBridge(config.BridgeName, config.mtu(), addresses); err != nil {
		return err
	}
	d.host.setRules(config.BridgeName, rules)
	d.networks[config.ID] = &bridgeNetwork{config: config, endpoints: make(map[string]*bridgeEndpoint)}
	return nil
}

func (d *driver) DeleteNetwork(id string) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	return d.deleteNetworkLocked(id)
}

func (d *driver) deleteNetworkLocked(id string) error {
	n, ok := d.networks[id]
	if !ok {
		return types.NotFoundErrorf("network %s does not exist", id)
	}
	var errs []error
	allFamilies := families{ipv4: true, ipv6: true}
	for eid, endpoint := range n.endpoints {
		errs = append(errs, d.unpublish(context.TODO(), endpoint, allFamilies))
		d.host.forgetNeighbors(n.config.BridgeName, endpoint.ipv4, endpoint.ipv6)
		errs = append(errs, d.host.deletePair(endpoint.host))
		delete(n.endpoints, eid)
	}
	delete(d.networks, id)
	errs = append(errs, d.host.deleteBridge(n.config.BridgeName))
	if n.config.dbExists {
		errs = append(errs, d.store.DeleteObject(n.config))
	}
	return errors.Join(errs...)
}

func (d *driver) network(id string) (*bridgeNetwork, error) {
	n, ok := d.networks[id]
	if !ok {
		return nil, driverapi.ErrNoNetwork(id)
	}
	return n, nil
}

// CreateEndpoint creates the link pair of an endpoint, which on Linux the
// driver creates in the host network namespace and libnetwork moves into the
// sandbox at join.
func (d *driver) CreateEndpoint(_ context.Context, nid, eid string, ifInfo driverapi.InterfaceInfo, _ map[string]any) error {
	if ifInfo == nil {
		return errors.New("invalid interface info passed")
	}
	d.mu.Lock()
	defer d.mu.Unlock()
	n, err := d.network(nid)
	if err != nil {
		return err
	}
	if _, ok := n.endpoints[eid]; ok {
		return driverapi.ErrEndpointExists(eid)
	}
	endpoint := &bridgeEndpoint{mac: ifInfo.MacAddress()}
	if address := ifInfo.Address(); address != nil {
		endpoint.ipv4, _ = netip.AddrFromSlice(address.IP.To4())
	}
	if address := ifInfo.AddressIPv6(); address != nil {
		endpoint.ipv6, _ = netip.AddrFromSlice(address.IP)
	}
	if endpoint.host, err = netutils.GenerateRandomName(vethPrefix, vethLen); err != nil {
		return err
	}
	if endpoint.peer, err = netutils.GenerateRandomName(vethPrefix, vethLen); err != nil {
		return err
	}
	if err := d.host.addPair(n.config.BridgeName, endpoint.host, endpoint.peer, n.config.mtu()); err != nil {
		return err
	}
	if endpoint.mac == nil {
		endpoint.mac = netutils.GenerateRandomMAC()
		if err := ifInfo.SetMacAddress(endpoint.mac); err != nil {
			return errors.Join(err, d.host.deletePair(endpoint.host))
		}
	}
	n.endpoints[eid] = endpoint
	return nil
}

func (d *driver) DeleteEndpoint(nid, eid string) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	n, err := d.network(nid)
	if err != nil {
		return err
	}
	endpoint, ok := n.endpoints[eid]
	if !ok {
		// The endpoints of a previous start are gone with their links.
		return driverapi.ErrNoEndpoint(eid)
	}
	delete(n.endpoints, eid)
	d.host.forgetNeighbors(n.config.BridgeName, endpoint.ipv4, endpoint.ipv6)
	return d.host.deletePair(endpoint.host)
}

func (d *driver) EndpointOperInfo(nid, eid string) (map[string]any, error) {
	d.mu.Lock()
	defer d.mu.Unlock()
	n, err := d.network(nid)
	if err != nil {
		return nil, err
	}
	endpoint, ok := n.endpoints[eid]
	if !ok {
		return nil, driverapi.ErrNoEndpoint(eid)
	}
	info := map[string]any{netlabel.MacAddress: endpoint.mac}
	if endpoint.exposed != nil {
		info[netlabel.ExposedPorts] = slices.Clone(endpoint.exposed)
	}
	if endpoint.ports != nil {
		bindings := make([]types.PortBinding, 0, len(endpoint.ports))
		for _, port := range endpoint.ports {
			bindings = append(bindings, port.Copy())
		}
		info[netlabel.PortMap] = bindings
	}
	return info, nil
}

func (d *driver) Join(_ context.Context, nid, eid string, _ string, jinfo driverapi.JoinInfo, epOpts, sbOpts map[string]any) error {
	bindings, exposed, err := connectivity(sbOpts)
	if err != nil {
		return err
	}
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
	endpoint.bindings, endpoint.exposed = bindings, exposed
	prefix := defaultContainerVethPrefix
	if n.config.ContainerIfacePrefix != "" {
		prefix = n.config.ContainerIfacePrefix
	}
	if err := jinfo.InterfaceName().SetNames(endpoint.peer, prefix, netlabel.GetIfname(epOpts)); err != nil {
		return err
	}
	if n.config.Internal {
		return nil
	}
	if err := jinfo.SetGateway(n.config.gatewayIPv4()); err != nil {
		return err
	}
	return jinfo.SetGatewayIPv6(n.config.gatewayIPv6())
}

func (d *driver) Leave(nid, eid string) error {
	d.mu.Lock()
	defer d.mu.Unlock()
	n, err := d.network(nid)
	if err != nil {
		return types.InternalMaskableErrorf("%v", err)
	}
	endpoint, ok := n.endpoints[eid]
	if !ok {
		return driverapi.ErrNoEndpoint(eid)
	}
	// libnetwork withdraws the ports before, but only logs if that fails.
	err = d.unpublish(context.TODO(), endpoint, families{ipv4: true, ipv6: true})
	endpoint.bindings, endpoint.exposed = nil, nil
	return err
}

func (*driver) IsBuiltIn() bool {
	return true
}

// networkConfig is the configuration of a bridge network, from its options and
// IPAM data. The store keeps it for the next start of the daemon.
type networkConfig struct {
	ID                   string
	BridgeName           string
	EnableIPv4           bool
	EnableIPv6           bool
	EnableIPMasquerade   bool
	Internal             bool
	MTU                  int
	ContainerIfacePrefix string
	// AddressIPv4 and AddressIPv6 are the addresses of the bridge, in the
	// subnets of the network.
	AddressIPv4 netip.Prefix
	AddressIPv6 netip.Prefix
	// DefaultGatewayIPv4 and DefaultGatewayIPv6 are the gateways that the
	// user chose instead of the bridge.
	DefaultGatewayIPv4 netip.Addr
	DefaultGatewayIPv6 netip.Addr
	// DefaultBindingIP is the Android address of published ports that name
	// none, 0.0.0.0 if not valid.
	DefaultBindingIP netip.Addr

	dbIndex  uint64
	dbExists bool
}

// parseNetworkOptions reads the options of a network as the Linux driver
// does, with the same defaults.
func parseNetworkOptions(id string, options map[string]any) (*networkConfig, error) {
	config := &networkConfig{ID: id, EnableIPMasquerade: true}
	if labels, ok := options[netlabel.GenericData].(map[string]string); ok {
		if err := config.fromLabels(labels); err != nil {
			return nil, err
		}
	}
	if value, ok := options[netlabel.EnableIPv4].(bool); ok {
		config.EnableIPv4 = value
	}
	if value, ok := options[netlabel.EnableIPv6].(bool); ok {
		config.EnableIPv6 = value
	}
	if value, ok := options[netlabel.Internal].(bool); ok {
		config.Internal = value
	}
	if config.BridgeName == "" {
		config.BridgeName = "br-" + id[:12]
	}
	if !config.EnableIPv4 && !config.EnableIPv6 {
		return nil, types.InvalidParameterErrorf("IPv4 or IPv6 must be enabled")
	}
	if config.MTU < 0 {
		return nil, types.InvalidParameterErrorf("invalid MTU number: %d", config.MTU)
	}
	return config, nil
}

func (c *networkConfig) fromLabels(labels map[string]string) error {
	unsupported := func(label, value string) error {
		return types.NotImplementedErrorf("bridge: %s=%s is not supported", label, value)
	}
	for _, label := range slices.Sorted(maps.Keys(labels)) {
		value := labels[label]
		var err error
		switch label {
		case bridge.BridgeName:
			c.BridgeName = value
		case netlabel.DriverMTU:
			c.MTU, err = strconv.Atoi(value)
		case netlabel.EnableIPv4:
			c.EnableIPv4, err = strconv.ParseBool(value)
		case netlabel.EnableIPv6:
			c.EnableIPv6, err = strconv.ParseBool(value)
		case bridge.EnableIPMasquerade:
			c.EnableIPMasquerade, err = strconv.ParseBool(value)
		case bridge.EnableICC:
			// Containers on the same bridge reach each other at layer 2, where
			// the netstack's bridge has no firewall.
			var icc bool
			if icc, err = strconv.ParseBool(value); err == nil && !icc {
				return unsupported(label, value)
			}
		case bridge.IPv4GatewayMode, bridge.IPv6GatewayMode:
			// Without NAT, the gateway to Android has no route back to the
			// network.
			if value != "nat" && value != "nat-unprotected" {
				return unsupported(label, value)
			}
		case bridge.InhibitIPv4:
			// A bridge without an IPv4 address is for routing without NAT.
			var inhibit bool
			if inhibit, err = strconv.ParseBool(value); err == nil && inhibit {
				return unsupported(label, value)
			}
		case bridge.TrustedHostInterfaces, netlabel.HostIPv4, netlabel.HostIPv6:
			if value != "" {
				return unsupported(label, value)
			}
		case netlabel.ContainerIfacePrefix:
			c.ContainerIfacePrefix = value
		case bridge.DefaultBindingIP:
			if c.DefaultBindingIP, err = netip.ParseAddr(value); err == nil {
				c.DefaultBindingIP = c.DefaultBindingIP.Unmap()
			}
		}
		if err != nil {
			return types.InvalidParameterErrorf("failed to parse %s value: %v (%s)", label, value, err)
		}
	}
	return nil
}

// processIPAM takes the bridge addresses and the default gateways from the
// IPAM data, as the Linux driver does.
func (c *networkConfig) processIPAM(ipV4Data, ipV6Data []driverapi.IPAMData) error {
	if len(ipV4Data) > 1 || len(ipV6Data) > 1 {
		return types.ForbiddenErrorf("bridge driver doesn't support multiple subnets")
	}
	for _, family := range []struct {
		enabled  bool
		data     []driverapi.IPAMData
		name     string
		anywhere string
		auxKey   string
		address  *netip.Prefix
		gateway  *netip.Addr
	}{
		{c.EnableIPv4, ipV4Data, "ipv4", "0.0.0.0/0", bridge.DefaultGatewayV4AuxKey, &c.AddressIPv4, &c.DefaultGatewayIPv4},
		{c.EnableIPv6, ipV6Data, "ipv6", "::/0", bridge.DefaultGatewayV6AuxKey, &c.AddressIPv6, &c.DefaultGatewayIPv6},
	} {
		if !family.enabled {
			continue
		}
		if len(family.data) == 0 || family.data[0].Pool.String() == family.anywhere {
			return types.InvalidParameterErrorf("%s pool is empty", family.name)
		}
		data := family.data[0]
		bridgeAddress := data.Pool
		if data.Gateway != nil {
			bridgeAddress = data.Gateway
		}
		prefix, err := toPrefix(bridgeAddress)
		if err != nil {
			return err
		}
		*family.address = prefix
		if gateway, ok := data.AuxAddresses[family.auxKey]; ok {
			address, _ := netip.AddrFromSlice(gateway.IP)
			address = address.Unmap()
			if !prefix.Contains(address) {
				return types.InvalidParameterErrorf("default gateway ip must be part of the network")
			}
			*family.gateway = address
		}
	}
	return nil
}

func toPrefix(network *net.IPNet) (netip.Prefix, error) {
	address, ok := netip.AddrFromSlice(network.IP)
	ones, _ := network.Mask.Size()
	if !ok {
		return netip.Prefix{}, types.InvalidParameterErrorf("invalid address %s", network)
	}
	address = address.Unmap()
	return netip.PrefixFrom(address, ones), nil
}

// conflicts reports why two networks cannot coexist, as in the Linux driver.
func (c *networkConfig) conflicts(o *networkConfig) error {
	if c.BridgeName == o.BridgeName {
		return errors.New("networks have same bridge name")
	}
	for _, pair := range [][2]netip.Prefix{{c.AddressIPv4, o.AddressIPv4}, {c.AddressIPv6, o.AddressIPv6}} {
		if pair[0].IsValid() && pair[1].IsValid() && pair[0].Masked().Overlaps(pair[1].Masked()) {
			return errors.New("networks have overlapping subnets")
		}
	}
	return nil
}

func (c *networkConfig) mtu() uint32 {
	if c.MTU == 0 {
		return defaultMTU
	}
	return uint32(c.MTU)
}

func (c *networkConfig) gatewayIPv4() net.IP {
	return gatewayOf(c.AddressIPv4, c.DefaultGatewayIPv4)
}

func (c *networkConfig) gatewayIPv6() net.IP {
	return gatewayOf(c.AddressIPv6, c.DefaultGatewayIPv6)
}

func gatewayOf(bridgeAddress netip.Prefix, chosen netip.Addr) net.IP {
	switch {
	case chosen.IsValid():
		return chosen.AsSlice()
	case bridgeAddress.IsValid():
		return bridgeAddress.Addr().AsSlice()
	}
	return nil
}
