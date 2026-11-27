//go:build (linux || android) && !arm64

package boot

import (
	specs "github.com/opencontainers/runtime-spec/specs-go"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (*Runtime) installSystemRuntimeFor(*vfs.MountNamespace, *specs.Spec) error { return nil }
