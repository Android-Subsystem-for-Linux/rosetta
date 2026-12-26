package volumes

import (
	"context"
	"errors"
	"fmt"
	"io"
	"slices"
	"strings"
	"sync/atomic"

	mobyContainer "github.com/moby/moby/api/types/container"
	mobyMount "github.com/moby/moby/api/types/mount"
	mobyClient "github.com/moby/moby/client"

	kit "kit.getarcane.app"
	"kit.getarcane.app/docker"

	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/containerlabel"
	"github.com/Android-Subsystem-for-Linux/rosetta/app/webui/go/pkg/registry"
)

type (
	HelperHost struct {
		Image       string
		NetworkMode mobyContainer.NetworkMode
		Binds       []string
		Mounts      []mobyMount.Mount
		Keep        bool
	}

	RuntimeImage struct {
		Image      string
		Source     string
		Entrypoint []string
		Command    []string
	}
)

const (
	toolsRepoPath   = "getarcaneapp/tools"
	ToolsImageLabel = "org.opencontainers.image.source=https://github.com/getarcaneapp/tools"
	ContainerLabel  = "dev.asl.webui.volume-helper"
	OwnerLabel      = "dev.asl.webui.volume-helper.owner"
)

var owner atomic.Pointer[string]

func ToolsImage(registrySetting string) string {
	return registry.WebUIRegistryHost(registrySetting) + "/" + toolsRepoPath + ":latest"
}

func SetOwner(instanceID string) {
	owner.Store(&instanceID)
}

func Labels() map[string]string {
	labels := map[string]string{
		containerlabel.InternalResourceLabel: "true",
		ContainerLabel:                       "true",
	}
	if instanceID := kit.FromPtr(owner.Load()); instanceID != "" {
		labels[OwnerLabel] = instanceID
	}
	return labels
}

func IsOwned(labels map[string]string) bool {
	instanceID := labels[OwnerLabel]
	return instanceID == "" || instanceID == kit.FromPtr(owner.Load())
}

func RemoveOptions() mobyClient.ContainerRemoveOptions {
	return mobyClient.ContainerRemoveOptions{
		Force:         true,
		RemoveVolumes: true,
	}
}

func IsHelperContainer(c mobyContainer.Summary) bool {
	if internal, _ := kit.ParseBool(c.Labels[containerlabel.InternalResourceLabel]); !internal {
		return false
	}
	if strings.EqualFold(c.Labels[ContainerLabel], "true") {
		return true
	}
	command := strings.ToLower(c.Command)
	return strings.Contains(command, "sleep") && strings.Contains(command, "infinity") && slices.ContainsFunc(c.Mounts, func(mounted mobyContainer.MountPoint) bool {
		return mounted.Destination == "/volume"
	})
}

func ListRunningContainers(ctx context.Context, dockerClient *mobyClient.Client) ([]mobyContainer.Summary, error) {
	running, err := dockerClient.ContainerList(ctx, mobyClient.ContainerListOptions{})
	if err != nil {
		return nil, fmt.Errorf("list containers: %w", err)
	}
	return slices.DeleteFunc(running.Items, IsHelperContainer), nil
}

func HostConfig(host HelperHost) *mobyContainer.HostConfig {
	return &mobyContainer.HostConfig{
		Binds:       host.Binds,
		Mounts:      host.Mounts,
		AutoRemove:  !host.Keep,
		NetworkMode: host.NetworkMode,
	}
}

func ResolveHelperImage(ctx context.Context, dockerClient *mobyClient.Client, toolsImage string) (string, error) {
	if _, err := dockerClient.ImageInspect(ctx, toolsImage); err == nil {
		return toolsImage, nil
	}

	pullReader, pullErr := dockerClient.ImagePull(ctx, toolsImage, mobyClient.ImagePullOptions{})
	if pullErr == nil {
		if pullReader == nil {
			pullErr = errors.New("helper image pull returned no response body")
		} else {
			defer func() { _ = pullReader.Close() }()
			if err := docker.RenderJSONMessageStream(pullReader, io.Discard); err != nil {
				pullErr = fmt.Errorf("read helper image pull response: %w", err)
			} else {
				return toolsImage, nil
			}
		}
	}

	return "", fmt.Errorf("failed to resolve helper image %q: %w", toolsImage, pullErr)
}

func buildRuntimeImage(image string, entrypoint, command []string, source string) RuntimeImage {
	return RuntimeImage{
		Image:      strings.TrimSpace(image),
		Entrypoint: append([]string(nil), entrypoint...),
		Command:    append([]string(nil), command...),
		Source:     source,
	}
}
