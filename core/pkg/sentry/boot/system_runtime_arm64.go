//go:build (linux || android) && arm64

package boot

import (
	"fmt"
	"path"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/pkg/sentry/extensions/xta64"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (r *Runtime) installSystemRuntimeFor(namespace *vfs.MountNamespace, spec *specs.Spec) error {
	target := xta64.BasePath
	for _, mount := range spec.Mounts {
		destination := path.Clean(mount.Destination)
		if destination == target || strings.HasPrefix(target, destination+"/") || strings.HasPrefix(destination, target+"/") {
			return fmt.Errorf("boot: OCI mount %q overlaps runtime resource %q", destination, target)
		}
	}
	if err := r.ensureMountTarget(namespace, target); err != nil {
		return fmt.Errorf("boot: 准备挂载点 %q: %w", target, err)
	}
	return r.bindResource(namespace, path.Join(r.decorfs.ResourcePath(), xta64.ResourceDir), target, true)
}
