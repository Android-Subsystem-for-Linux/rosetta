// Package containerlabel defines and looks up WebUI container labels and helper network/security options.
package containerlabel

import (
	"context"
	"log/slog"
	"slices"
	"strings"

	mobyContainer "github.com/moby/moby/api/types/container"
	mobyNetwork "github.com/moby/moby/api/types/network"
	mobyClient "github.com/moby/moby/client"

	kit "kit.getarcane.app"
)

const (
	// AutoHealLabel opts a container in to auto-heal, which the auto-heal opt-in mode requires.
	AutoHealLabel = "dev.asl.webui.auto-heal"
	// InternalResourceLabel marks helper containers, volumes, and caches owned by the WebUI runtime.
	InternalResourceLabel = "dev.asl.webui.internal.resource"
	// HiddenResourceLabel hides a container or Compose service from default listings.
	HiddenResourceLabel = "dev.asl.webui.hidden"
)

// Value looks up name, accepting other spellings; among conflicting ones the
// smallest key wins so the answer does not depend on map iteration order.
func Value(labels map[string]string, name string) (string, bool) {
	value, ok := labels[name]
	if ok {
		return value, true
	}
	var matched string
	for key, candidate := range labels {
		if strings.EqualFold(strings.TrimSpace(key), name) && (!ok || key < matched) {
			matched, value, ok = key, candidate, true
		}
	}
	return value, ok
}

// IsEnabled reports whether the label name is present with a true value.
func IsEnabled(labels map[string]string, name string) bool {
	value, ok := Value(labels, name)
	if !ok {
		return false
	}
	enabled, parsed := kit.ParseBool(value)
	return parsed && enabled
}

// AttachedNetworkMode clears a network mode that names none of the attached
// endpoints (a disconnected network, "default", or a network ID), so the create
// derives its primary network from the endpoints instead.
func AttachedNetworkMode(mode mobyContainer.NetworkMode, endpoints map[string]*mobyNetwork.EndpointSettings) mobyContainer.NetworkMode {
	if _, attached := endpoints[string(mode)]; attached || len(endpoints) == 0 || mode.IsHost() || mode.IsNone() || mode.IsContainer() {
		return mode
	}
	return ""
}

// HelperSecurityOpt inherits the caller's SecurityOpt slice and appends
// "label=disable" on non-privileged SELinux hosts when no label option is set,
// allowing short-lived helper containers to access the Docker socket.
func HelperSecurityOpt(
	ctx context.Context,
	hostConfig *mobyContainer.HostConfig,
	queryInfo func(context.Context) (mobyClient.SystemInfoResult, error),
) []string {
	cfg := kit.FromPtr(hostConfig)
	securityOpt := slices.Clone(cfg.SecurityOpt)
	if cfg.Privileged || slices.ContainsFunc(securityOpt, func(opt string) bool {
		return strings.HasPrefix(strings.TrimSpace(opt), "label")
	}) || queryInfo == nil {
		return securityOpt
	}

	infoResult, infoErr := queryInfo(ctx)
	if infoErr != nil {
		slog.DebugContext(ctx, "Failed to query daemon info for SELinux detection", "error", infoErr)
		return securityOpt
	}
	if slices.Contains(infoResult.Info.SecurityOptions, "name=selinux") {
		securityOpt = append(securityOpt, "label=disable")
	}
	return securityOpt
}
