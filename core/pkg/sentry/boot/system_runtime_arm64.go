//go:build (linux || android) && arm64

package boot

import (
	"fmt"
	"path"
	"strings"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/xta64"
	"github.com/LukeXeon/rosetta/core/pkg/sentry/fsimpl/decorfs"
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
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	source := r.decorfs.PrepareResourceMount(xta64.ResourceDir)
	mount, err := fs.MountDisconnected(ctx, r.SetupCreds, "", decorfs.Name, &vfs.MountOptions{
		ReadOnly: true, GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true, InternalData: source},
	})
	if err != nil {
		return err
	}
	defer mount.DecRef(ctx)
	namespaceRoot := namespace.Root(ctx)
	defer namespaceRoot.DecRef(ctx)
	return fs.ConnectMountAt(ctx, r.SetupCreds, mount, &vfs.PathOperation{
		Root: namespaceRoot, Start: namespaceRoot, Path: fspath.Parse(xta64.BasePath),
	})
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
