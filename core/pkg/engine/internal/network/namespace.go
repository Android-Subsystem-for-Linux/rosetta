package network

import (
	"fmt"
	"net"
	"strconv"
	"strings"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/moby/moby/v2/daemon/libnetwork/osl"
	"golang.org/x/sys/unix"
)

// Containers changes the network stacks of containers: the initial network
// namespaces of their Sentries, which IContainer configures.
type Containers interface {
	// ContainerByPID returns the Rosetta container whose Sentry has pid.
	ContainerByPID(pid int) (string, bool)
	// AddNetworkInterface adds an interface on link, which the callee owns.
	AddNetworkInterface(containerID string, link int, config *hostedpb.NetworkInterface) error
	RemoveNetworkInterface(containerID, name string) error
	AddRoute(containerID string, route *hostedpb.Route) error
	RemoveRoute(containerID string, route *hostedpb.Route) error
}

// Namespace implements osl.Network. libnetwork names the network namespace
// of a task by /proc/<pid>/ns/net of its process, which for a Rosetta
// container is its Sentry.
func (h *Host) Namespace(path string) (osl.NetworkNamespace, error) {
	raw, ok := strings.CutPrefix(path, "/proc/")
	if ok {
		raw, ok = strings.CutSuffix(raw, "/ns/net")
	}
	pid, err := strconv.Atoi(raw)
	if !ok || err != nil {
		return nil, fmt.Errorf("network: %q is not the network namespace of a process", path)
	}
	container, ok := h.containers.ContainerByPID(pid)
	if !ok {
		return nil, fmt.Errorf("network: no container has its Sentry at PID %d: %w", pid, unix.ESRCH)
	}
	return &namespace{host: h, container: container}, nil
}

// namespace is the initial network namespace of a container.
type namespace struct {
	host      *Host
	container string
}

func (n *namespace) AddInterface(srcName, dstName string, mac net.HardwareAddr, addresses []*net.IPNet) error {
	link, mtu, err := n.host.peerLink(srcName)
	if err != nil {
		return err
	}
	config := &hostedpb.NetworkInterface{Name: dstName, Mac: mac, Mtu: mtu}
	for _, address := range addresses {
		config.Addresses = append(config.Addresses, address.String())
	}
	return n.host.containers.AddNetworkInterface(n.container, link, config)
}

func (n *namespace) RemoveInterface(dstName string) error {
	return n.host.containers.RemoveNetworkInterface(n.container, dstName)
}

func (n *namespace) AddRoute(destination *net.IPNet, gateway net.IP, dstName string) error {
	return n.host.containers.AddRoute(n.container, route(destination, gateway, dstName))
}

func (n *namespace) RemoveRoute(destination *net.IPNet, gateway net.IP, dstName string) error {
	return n.host.containers.RemoveRoute(n.container, route(destination, gateway, dstName))
}

func route(destination *net.IPNet, gateway net.IP, dstName string) *hostedpb.Route {
	r := &hostedpb.Route{Destination: destination.String(), Interface: dstName}
	if gateway != nil {
		r.Gateway = gateway.String()
	}
	return r
}
