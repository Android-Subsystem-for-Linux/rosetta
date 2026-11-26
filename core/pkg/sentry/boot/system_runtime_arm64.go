//go:build (linux || android) && arm64

package boot

import (
	"fmt"
	"path"
	"strings"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/xta64"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/kernfs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (r *Runtime) installSystemRuntime(namespace *vfs.MountNamespace) error {
	for _, mount := range r.Spec.Mounts {
		destination := path.Clean(mount.Destination)
		if destination == "/sys" && mount.Type == "sysfs" {
			continue
		}
		target := xta64.BasePath
		if destination == target || strings.HasPrefix(target, destination+"/") || strings.HasPrefix(destination, target+"/") {
			return fmt.Errorf("boot: OCI mount %q overlaps runtime resource %q", destination, target)
		}
	}
	return r.bindResource(namespace, path.Join(r.decorfs.ResourcePath(), xta64.ResourceDir), xta64.BasePath, true)
}

// runtimeMountpoint covers a permanently empty sysfs directory, so a locked
// mount on it hides no sysfs contents from a child user namespace.
//
// +stateify savable
type runtimeMountpoint struct{ kernfs.StaticDirectory }

func (*runtimeMountpoint) IsEmptyDir() bool { return true }

// Populate the disconnected sysfs before it is published.
func (r *Runtime) prepareSystemRuntimeMountpoint(root vfs.VirtualDentry) error {
	ctx := r.Kernel.SupervisorContext()
	dir, name := path.Split(strings.TrimPrefix(xta64.BasePath, "/sys/"))
	parent, err := root.Dentry().Impl().(*kernfs.Dentry).WalkDentryTree(ctx, r.Kernel.VFS(), fspath.Parse(dir))
	if err != nil {
		return err
	}
	defer parent.DecRef(ctx)
	directory := parent.Inode().(interface {
		Populate(map[string]kernfs.Inode) uint32
		IncLinks(uint32)
		DevMinor() uint32
	})
	fs := root.Mount().Filesystem().Impl().(interface{ NextIno() uint64 })
	point := &runtimeMountpoint{}
	point.Init(ctx, r.SetupCreds, linux.UNNAMED_MAJOR, directory.DevMinor(), fs.NextIno(), 0o555, kernfs.GenericDirectoryFDOptions{})
	point.InitRefs()
	directory.IncLinks(directory.Populate(map[string]kernfs.Inode{name: point}))
	return nil
}
