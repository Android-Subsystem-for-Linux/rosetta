//go:build linux

package decorfs

import (
	"errors"
	"io/fs"
	"path"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/log"
)

// PrepareResourceMount selects a directory relative to the injected Resources root.
func (ft *FilesystemType) PrepareResourceMount(dir string) *PreparedMount {
	return &PreparedMount{fs: ft, source: dir, resource: true, readonly: true}
}

func (fs *filesystem) newResourceRoot() (*dentry, error) {
	root := fs.newSyntheticDentry(&createSyntheticOpts{mode: linux.ModeDirectory | 0o555})
	root.IncRef() // filesystem reference, including a failed mount
	fs.root = root
	if err := fs.populateResources(root, fs.source); err != nil {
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
