//go:build linux

package decorfs

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"path"
	"slices"
	"strings"

	"github.com/Android-Subsystem-for-Linux/rosetta/core/assets"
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

const resourceMetadataName = ".metadata"

// resourceDirMetadata is the per-directory hidden metadata consumed solely by
// decorfs when populating a read-only resource tree.
type resourceDirMetadata struct {
	Executables []string          `json:"executables"`
	Symlinks    map[string]string `json:"symlinks"`
}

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

func validateResourceMetadataName(dir, name string) error {
	if name == "" || name == "." || name == ".." || name == resourceMetadataName ||
		strings.ContainsAny(name, "/\x00") {
		return fmt.Errorf("decorfs: invalid %s entry name %q in %q", resourceMetadataName, name, dir)
	}
	return nil
}

func loadResourceDirMetadata(resources assets.Resources, dir string) (resourceDirMetadata, error) {
	metaPath := path.Join(dir, resourceMetadataName)
	data, err := resources.ReadFile(metaPath)
	if err != nil {
		return resourceDirMetadata{}, fmt.Errorf("decorfs: read %q: %w", metaPath, err)
	}
	var meta resourceDirMetadata
	dec := json.NewDecoder(bytes.NewReader(data))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&meta); err != nil {
		return resourceDirMetadata{}, fmt.Errorf("decorfs: decode %q: %w", metaPath, err)
	}
	var trailing any
	if err := dec.Decode(&trailing); !errors.Is(err, io.EOF) {
		return resourceDirMetadata{}, fmt.Errorf("decorfs: trailing data in %q", metaPath)
	}
	return meta, nil
}

func resolveResourceMetadata(
	resources assets.Resources,
	dir string,
	entries []assets.Entry,
) (map[string]struct{}, map[string]string, error) {
	hasMetadata := false
	regulars := make(map[string]struct{}, len(entries))
	allNames := make(map[string]struct{}, len(entries))
	for _, entry := range entries {
		if entry.Name == resourceMetadataName {
			if entry.Mode.IsDir() {
				return nil, nil, fmt.Errorf("decorfs: %q in %q must be a regular file", resourceMetadataName, dir)
			}
			hasMetadata = true
			continue
		}
		allNames[entry.Name] = struct{}{}
		if !entry.Mode.IsDir() {
			regulars[entry.Name] = struct{}{}
		}
	}
	if !hasMetadata {
		return nil, nil, nil
	}
	meta, err := loadResourceDirMetadata(resources, dir)
	if err != nil {
		return nil, nil, err
	}
	execSet := make(map[string]struct{}, len(meta.Executables))
	for _, name := range meta.Executables {
		if err := validateResourceMetadataName(dir, name); err != nil {
			return nil, nil, err
		}
		if _, dup := execSet[name]; dup {
			return nil, nil, fmt.Errorf("decorfs: duplicate executable %q in %q/%s", name, dir, resourceMetadataName)
		}
		if _, ok := regulars[name]; !ok {
			return nil, nil, fmt.Errorf("decorfs: executable %q is not a regular file in %q", name, dir)
		}
		execSet[name] = struct{}{}
	}
	for name, target := range meta.Symlinks {
		if err := validateResourceMetadataName(dir, name); err != nil {
			return nil, nil, err
		}
		if target == "" || strings.ContainsRune(target, '\x00') {
			return nil, nil, fmt.Errorf("decorfs: invalid symlink target %q for %q in %q", target, name, dir)
		}
		if _, exists := allNames[name]; exists {
			return nil, nil, fmt.Errorf("decorfs: symlink %q collides with existing entry in %q", name, dir)
		}
	}
	return execSet, meta.Symlinks, nil
}

// This tree is private until GetFilesystem returns. Size, permissions, and
// symlinks are materialized here; the first guest open acquires a file's FD.
func (fs *filesystem) populateResources(parent *dentry, dir string) error {
	resources := fs.vfsfs.FilesystemType().(*FilesystemType).resources
	entries, err := resources.ReadDir(dir)
	if err != nil {
		return err
	}
	execSet, symlinks, err := resolveResourceMetadata(resources, dir, entries)
	if err != nil {
		return err
	}
	for _, entry := range entries {
		if entry.Name == resourceMetadataName {
			continue
		}
		mode := linux.FileMode(linux.ModeRegular | 0o444)
		if entry.Mode.IsDir() {
			mode = linux.ModeDirectory | 0o555
		} else if _, ok := execSet[entry.Name]; ok {
			mode = linux.ModeRegular | 0o555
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
	if len(symlinks) > 0 {
		names := make([]string, 0, len(symlinks))
		for name := range symlinks {
			names = append(names, name)
		}
		slices.Sort(names)
		for _, name := range names {
			child := fs.newSyntheticDentry(&createSyntheticOpts{
				mode:          linux.ModeSymlink | 0o777,
				symlinkTarget: symlinks[name],
			})
			parent.cacheNewChildLocked(child, name)
			parent.syntheticChildren++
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
