//go:build (linux || android) && arm64

package boot

import (
	"errors"
	"fmt"
	"io"
	"path"
	"strings"

	"github.com/LukeXeon/rosetta/core/pkg/sentry/extensions/systemruntime"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fspath"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/tmpfs"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
	"gvisor.dev/gvisor/pkg/usermem"
)

func (r *Runtime) installSystemRuntime(namespace *vfs.MountNamespace) error {
	for _, mount := range r.Spec.Mounts {
		destination := path.Clean(mount.Destination)
		if destination == "/sys" && mount.Type == "sysfs" {
			continue
		}
		target := systemruntime.BasePath
		if destination == target || strings.HasPrefix(target, destination+"/") || strings.HasPrefix(destination, target+"/") {
			return fmt.Errorf("boot: OCI mount %q overlaps runtime resource %q", destination, target)
		}
	}
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	mount, err := fs.MountDisconnected(ctx, r.SetupCreds, "", tmpfs.Name, &vfs.MountOptions{
		GetFilesystemOptions: vfs.GetFilesystemOptions{InternalMount: true},
	})
	if err != nil {
		return err
	}
	defer mount.DecRef(ctx)
	root := vfs.MakeVirtualDentry(mount, mount.Root())
	loader := systemruntime.New(r.resources)
	for _, name := range []string{"box64", "REVISION", "SHA256SUMS"} {
		mode := uint16(0o444)
		if name == "box64" {
			mode = 0o555
		}
		if err := r.installSystemFile(root, loader, name, name, mode); err != nil {
			return err
		}
	}
	for _, directory := range []string{"lib", "licenses"} {
		names, err := loader.ReadDir(directory)
		if err != nil {
			return err
		}
		for _, name := range names {
			mode := uint16(0o444)
			if directory == "lib" && name != "box64rc" {
				mode = 0o555
			}
			if err := r.installSystemFile(root, loader, path.Join(directory, name), path.Join(directory, name), mode); err != nil {
				return err
			}
		}
	}
	if err := fs.SetMountReadOnly(mount, true); err != nil {
		return err
	}
	namespaceRoot := namespace.Root(ctx)
	defer namespaceRoot.DecRef(ctx)
	return fs.ConnectMountAt(ctx, r.SetupCreds, mount, &vfs.PathOperation{
		Root: namespaceRoot, Start: namespaceRoot, Path: fspath.Parse(systemruntime.BasePath),
	})
}

// Prepare only inside the disconnected guest sysfs, before it is mounted or
// made readonly. kernfs already supports synthetic mountpoints; no tree patch.
func (r *Runtime) prepareSystemRuntimeMountpoint(root vfs.VirtualDentry) error {
	return r.Kernel.VFS().MakeSyntheticMountpoint(r.Kernel.SupervisorContext(),
		strings.TrimPrefix(systemruntime.BasePath, "/sys"), root, r.SetupCreds)
}

func (r *Runtime) installSystemFile(root vfs.VirtualDentry, loader *systemruntime.Loader, destination, name string, mode uint16) error {
	input, err := loader.Open(name)
	if err != nil {
		return err
	}
	defer func() { _ = input.Close() }()
	ctx := r.Kernel.SupervisorContext()
	fs := r.Kernel.VFS()
	if err := fs.MkdirAllAt(ctx, path.Dir(destination), root, r.SetupCreds, &vfs.MkdirOptions{Mode: 0o755}, true); err != nil {
		return err
	}
	target := &vfs.PathOperation{Root: root, Start: root, Path: fspath.Parse(destination)}
	file, err := fs.OpenAt(ctx, r.SetupCreds, target, &vfs.OpenOptions{Flags: linux.O_CREAT | linux.O_EXCL | linux.O_WRONLY, Mode: 0o600})
	if err != nil {
		return err
	}
	defer file.DecRef(ctx)
	buffer := make([]byte, 128<<10)
	for {
		n, readErr := input.Read(buffer)
		if n != 0 {
			written, writeErr := file.Write(ctx, usermem.BytesIOSequence(buffer[:n]), vfs.WriteOptions{})
			if writeErr != nil {
				return writeErr
			}
			if written != int64(n) {
				return io.ErrShortWrite
			}
		}
		if errors.Is(readErr, io.EOF) {
			break
		}
		if readErr != nil {
			return readErr
		}
	}
	return fs.SetStatAt(ctx, r.SetupCreds, target, &vfs.SetStatOptions{Stat: linux.Statx{Mask: linux.STATX_MODE, Mode: linux.ModeRegular | mode}})
}
