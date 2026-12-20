package engine

import (
	"context"
	"fmt"
	"strconv"
	"strings"

	hostedpb "github.com/Android-Subsystem-for-Linux/rosetta/contracts/proto/asl/hosted"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/goasync"
	"github.com/Android-Subsystem-for-Linux/rosetta/runtime/core/sentry/pkg/hosted/netring"
	"github.com/containerd/errdefs"
	"github.com/opencontainers/runtime-spec/specs-go"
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

func (c containerNetworks) AddNetworkInterface(containerID string, fds netring.RingFDs, config *hostedpb.NetworkInterface) error {
	encoded, err := proto.Marshal(config)
	if err != nil {
		netring.CloseFDs(fds)
		return err
	}
	return goasync.AwaitVoid(context.Background(), func(cb goasync.VoidCompletion) goasync.CancelHandle {
		return c.host.AddNetworkInterfaceAsync(containerID, int64(fds.MemFD), int64(fds.TxEventFD), int64(fds.RxEventFD), encoded, cb)
	})
}

func (c containerNetworks) RemoveNetworkInterface(containerID, name string) error {
	return goasync.AwaitVoid(context.Background(), func(cb goasync.VoidCompletion) goasync.CancelHandle {
		return c.host.RemoveNetworkInterfaceAsync(containerID, name, cb)
	})
}

func (c containerNetworks) AddRoute(containerID string, route *hostedpb.Route) error {
	encoded, err := proto.Marshal(route)
	if err != nil {
		return err
	}
	return goasync.AwaitVoid(context.Background(), func(cb goasync.VoidCompletion) goasync.CancelHandle {
		return c.host.AddRouteAsync(containerID, encoded, cb)
	})
}

func (c containerNetworks) RemoveRoute(containerID string, route *hostedpb.Route) error {
	encoded, err := proto.Marshal(route)
	if err != nil {
		return err
	}
	return goasync.AwaitVoid(context.Background(), func(cb goasync.VoidCompletion) goasync.CancelHandle {
		return c.host.RemoveRouteAsync(containerID, encoded, cb)
	})
}

func (c containerNetworks) Connect(containerID, network, address string) (int, error) {
	fd, err := goasync.AwaitInt64(context.Background(), func(cb goasync.Int64Completion) goasync.CancelHandle {
		return c.host.ConnectAsync(containerID, network, address, cb)
	})
	return int(fd), err
}

func (c containerNetworks) Redirect(containerID, network, guestAddress, hostAddress string) error {
	return goasync.AwaitVoid(context.Background(), func(cb goasync.VoidCompletion) goasync.CancelHandle {
		return c.host.RedirectAsync(containerID, network, guestAddress, hostAddress, cb)
	})
}

func (c containerNetworks) Stats(containerID string) (*hostedpb.ContainerStats, error) {
	encoded, err := goasync.AwaitBytes(context.Background(), func(cb goasync.BytesCompletion) goasync.CancelHandle {
		return c.host.StatsAsync(containerID, cb)
	})
	if err != nil {
		return nil, err
	}
	stats := new(hostedpb.ContainerStats)
	return stats, proto.Unmarshal(encoded, stats)
}

// sharedNamespaces records /proc/<pid>/ns/* targets requested by an OCI spec.
type sharedNamespaces struct {
	netPID uint32
	pidPID uint32
	ipcPID uint32
}

func parseProcNamespacePID(nsType specs.LinuxNamespaceType, nsPath, suffix string) (uint32, error) {
	raw, ok := strings.CutPrefix(nsPath, "/proc/")
	if ok {
		raw, ok = strings.CutSuffix(raw, "/ns/"+suffix)
	}
	pid, err := strconv.ParseUint(raw, 10, 32)
	if !ok || err != nil || pid == 0 {
		return 0, fmt.Errorf("joining %s namespace %s: %w", nsType, nsPath, errdefs.ErrNotImplemented)
	}
	return uint32(pid), nil
}

// parseSharedNamespaces extracts joined /proc/<pid>/ns/{net,pid,ipc} targets
// from the OCI spec and rejects unsupported namespace join paths.
func parseSharedNamespaces(spec *specs.Spec) (sharedNamespaces, error) {
	var shared sharedNamespaces
	if spec.Linux == nil {
		return shared, nil
	}
	for _, ns := range spec.Linux.Namespaces {
		if ns.Path == "" {
			continue
		}
		var err error
		switch ns.Type {
		case specs.NetworkNamespace:
			shared.netPID, err = parseProcNamespacePID(ns.Type, ns.Path, "net")
		case specs.PIDNamespace:
			shared.pidPID, err = parseProcNamespacePID(ns.Type, ns.Path, "pid")
		case specs.IPCNamespace:
			shared.ipcPID, err = parseProcNamespacePID(ns.Type, ns.Path, "ipc")
		default:
			return sharedNamespaces{}, fmt.Errorf("joining %s namespace %s: %w", ns.Type, ns.Path, errdefs.ErrNotImplemented)
		}
		if err != nil {
			return sharedNamespaces{}, err
		}
	}
	return shared, nil
}

// sentryNetwork selects the Sentry network of a standalone container from the
// network namespace in its OCI spec, as runsc reads the namespace that it runs
// in. dockerd asks for a new network namespace when libnetwork configures the
// container's network: like the namespace that runc creates, the Sentry then
// starts with only lo. Without a network namespace (--network host) the
// container uses hostinet directly on the Android host network stack.
func sentryNetwork(spec *specs.Spec) string {
	if spec.Linux != nil {
		for _, ns := range spec.Linux.Namespaces {
			if ns.Type == specs.NetworkNamespace {
				return "none"
			}
		}
	}
	return "host"
}
