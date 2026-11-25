package engine

import (
	"encoding/json"
	"fmt"

	hostedpb "github.com/LukeXeon/rosetta/core/api/rosetta/hosted"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/gateway"
	"github.com/containerd/errdefs"
	"github.com/opencontainers/runtime-spec/specs-go"
	"golang.org/x/sys/unix"
	"google.golang.org/protobuf/proto"
)

// containerNetworks gives the engine's network the network stacks of the
// containers that host runs.
type containerNetworks struct {
	host    Host
	runtime *taskRuntime
}

func (c containerNetworks) ContainerByPID(pid int) (string, bool) {
	return c.runtime.containerByPID(uint32(pid))
}

func (c containerNetworks) AddNetworkInterface(containerID string, link int, config *hostedpb.NetworkInterface) error {
	encoded, err := proto.Marshal(config)
	if err != nil {
		_ = unix.Close(link)
		return err
	}
	return c.host.AddNetworkInterface(containerID, int64(link), encoded)
}

func (c containerNetworks) RemoveNetworkInterface(containerID, name string) error {
	return c.host.RemoveNetworkInterface(containerID, name)
}

func (c containerNetworks) AddRoute(containerID string, route *hostedpb.Route) error {
	encoded, err := proto.Marshal(route)
	if err != nil {
		return err
	}
	return c.host.AddRoute(containerID, encoded)
}

func (c containerNetworks) RemoveRoute(containerID string, route *hostedpb.Route) error {
	encoded, err := proto.Marshal(route)
	if err != nil {
		return err
	}
	return c.host.RemoveRoute(containerID, encoded)
}

func (c containerNetworks) Connect(containerID, network, address string) (int, error) {
	fd, err := c.host.Connect(containerID, network, address)
	return int(fd), err
}

func (c containerNetworks) Redirect(containerID, network, guestAddress, hostAddress string) error {
	return c.host.Redirect(containerID, network, guestAddress, hostAddress)
}

func (c containerNetworks) Stats(containerID string) (*hostedpb.ContainerStats, error) {
	encoded, err := c.host.Stats(containerID)
	if err != nil {
		return nil, err
	}
	stats := new(hostedpb.ContainerStats)
	return stats, proto.Unmarshal(encoded, stats)
}

// withSentryNetwork selects the Sentry network of a container from the network
// namespace in its OCI spec, as runsc reads the namespace that it runs in.
// dockerd asks for a new network namespace when libnetwork configures the
// container's network: like the namespace that runc creates, the Sentry then
// starts with only lo. Without a network namespace the container uses the
// host's network, which for a Sentry is its NAT gateway, as the slirp
// interface is in rootless Docker. An annotation in the spec takes precedence,
// as runsc flags do in containerd-shim-runsc-v1.
func withSentryNetwork(raw []byte) ([]byte, error) {
	var spec specs.Spec
	if err := json.Unmarshal(raw, &spec); err != nil {
		return nil, fmt.Errorf("decoding the OCI spec: %w", err)
	}
	if _, ok := spec.Annotations[gateway.NetworkAnnotation]; ok {
		return raw, nil
	}
	network := "sandbox"
	if spec.Linux != nil {
		for _, ns := range spec.Linux.Namespaces {
			if ns.Type != specs.NetworkNamespace {
				continue
			}
			if ns.Path != "" {
				return nil, fmt.Errorf("joining network namespace %s: %w", ns.Path, errdefs.ErrNotImplemented)
			}
			network = "none"
		}
	}
	if spec.Annotations == nil {
		spec.Annotations = make(map[string]string)
	}
	spec.Annotations[gateway.NetworkAnnotation] = network
	return json.Marshal(&spec)
}
