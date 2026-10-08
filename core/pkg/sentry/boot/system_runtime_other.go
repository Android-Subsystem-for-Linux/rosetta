//go:build (linux || android) && !arm64

package boot

import "gvisor.dev/gvisor/pkg/sentry/vfs"

func (*Runtime) installSystemRuntime(*vfs.MountNamespace) error         { return nil }
func (*Runtime) prepareSystemRuntimeMountpoint(vfs.VirtualDentry) error { return nil }
