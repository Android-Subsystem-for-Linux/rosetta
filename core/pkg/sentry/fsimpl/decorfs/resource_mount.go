//go:build linux

package decorfs

import (
	"errors"
	"fmt"
	"io/fs"
	"os"
	"path"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/log"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// MountResources creates the files mount source and the two mountpoints in the
// source namespace, then mounts the host files directory and the APK tree at
// them. Only Sentry holds this namespace.
func (ft *FilesystemType) MountResources(k *kernel.Kernel, creds *auth.Credentials) error {
	filesDir := ft.filesPath()
	resourcePath := ft.ResourcePath()
	if err := os.MkdirAll(filesDir, 0o700); err != nil {
		return err
	}
	files, err := ft.PrepareMount(MountOptions{Source: filesDir, RequireDirectory: true})
	if err != nil {
		return err
	}
	defer files.Close()
	ctx := k.SupervisorContext()
	fs := k.VFS()
	namespace, err := fs.NewMountNamespace(ctx, creds, "", tmpfs.Name, &vfs.MountOptions{}, k)
	if err != nil {
		return err
	}
	// Transfer the namespace reference to the registered filesystem type.
	ft.sourceNamespace = namespace
	root := namespace.Root(ctx)
	defer root.DecRef(ctx)
	if err := fs.MkdirAllAt(ctx, filesDir, root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return err
	}
	if err := fs.MkdirAllAt(ctx, resourcePath, root, creds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return err
	}
	for _, mount := range []struct {
		path   string
		source *PreparedMount
	}{
		{filesDir, files},
		{resourcePath, &PreparedMount{fs: ft, resource: true, readonly: true}},
	} {
		target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(mount.path)}
		if _, err := fs.MountAt(ctx, creds, "", target, Name, &vfs.MountOptions{
			ReadOnly: mount.source.readonly, GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true, InternalData: mount.source},
		}); err != nil {
			return fmt.Errorf("decorfs: mount %q: %w", mount.path, err)
		}
	}
	return nil
}

// filesPath is the App's files directory's absolute path on the host; the source
// namespace mirrors it as the mountpoint.
func (ft *FilesystemType) filesPath() string {
	return path.Join(ft.dataDir, "files")
}

// ResourcePath returns the APK tree's absolute mountpoint in the source
// namespace for dataDir.
func ResourcePath(dataDir string) string {
	return path.Join(dataDir, "assets")
}

// ResourcePath is the APK tree's absolute mountpoint in the source namespace.
func (ft *FilesystemType) ResourcePath() string {
	return ResourcePath(ft.dataDir)
}

// SourceRoot returns an owned reference for path lookup outside the container.
func (ft *FilesystemType) SourceRoot(ctx context.Context) vfs.VirtualDentry {
	return ft.sourceNamespace.Root(ctx)
}

func (fs *filesystem) newResourceRoot() (*dentry, error) {
	root := fs.newSyntheticDentry(&createSyntheticOpts{mode: linux.ModeDirectory | 0o555})
	root.IncRef() // filesystem reference, including a failed mount
	fs.root = root
	if err := fs.populateResources(root, "."); err != nil {
		return nil, err
	}
	root.IncRef() // mount reference
	return root, nil
}

// This tree is private until GetFilesystem returns. Size and mode are metadata;
// the first guest open acquires the inode's shared FD.
func (fs *filesystem) populateResources(parent *dentry, dir string) error {
	resources := fs.vfsfs.FilesystemType().(*FilesystemType).resources
	entries, err := resources.ReadDir(dir)
	if err != nil {
		return err
	}
	for _, entry := range entries {
		mode := linux.FileMode(entry.Mode.Perm()) | linux.ModeRegular
		if entry.Mode.IsDir() {
			mode = linux.FileMode(entry.Mode.Perm()) | linux.ModeDirectory
		}
		child := fs.newSyntheticDentry(&createSyntheticOpts{mode: mode})
		parent.cacheNewChildLocked(child, entry.Name)
		parent.syntheticChildren++
		name := path.Join(dir, entry.Name)
		if entry.Mode.IsDir() {
			parent.incLinks()
			if err := fs.populateResources(child, name); err != nil {
				return err
			}
		} else {
			child.inode.resource = name
			child.inode.size.Store(uint64(entry.Size))
		}
	}
	return nil
}

func (i *inode) openResource() (handle, error) {
	raw, err := i.fs.vfsfs.FilesystemType().(*FilesystemType).resources.OpenFD(i.resource)
	if err != nil {
		var errno unix.Errno
		if errors.As(err, &errno) {
			return noHandle, errno
		}
		if errors.Is(err, fs.ErrNotExist) {
			return noHandle, unix.ENOENT
		}
		log.Warningf("decorfs: open resource %q: %v", i.resource, err)
		return noHandle, unix.EIO
	}
	return handle{fd: int32(raw)}, nil
}
