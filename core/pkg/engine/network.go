package engine

import (
	"encoding/json"
	"fmt"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/gateway"
	"github.com/containerd/errdefs"
	"github.com/opencontainers/runtime-spec/specs-go"
)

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
