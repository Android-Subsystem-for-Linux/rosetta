//go:build linux || android

package boot

import (
	"fmt"
	"path"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// installSystemRuntimeFor binds the whole resource tree read-only at assets.MountPath.
// Every packaged file keeps its relative path, so a component that only publishes
// files needs no mount code of its own.
func (r *Runtime) installSystemRuntimeFor(namespace *vfs.MountNamespace, spec *specs.Spec) error {
	target := assets.MountPath
	for _, mount := range spec.Mounts {
		destination := path.Clean(mount.Destination)
		if destination == target || strings.HasPrefix(target, destination+"/") ||
			strings.HasPrefix(destination, target+"/") {
			return fmt.Errorf("boot: OCI mount %q overlaps runtime resource %q", destination, target)
		}
	}
	if err := r.ensureMountTarget(namespace, target); err != nil {
		return fmt.Errorf("boot: 准备挂载点 %q: %w", target, err)
	}
	return r.bindResource(namespace, r.decorfs.ResourcePath(), target, true)
}
