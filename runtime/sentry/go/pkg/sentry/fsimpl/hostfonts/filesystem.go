//go:build linux || android

// Package hostfonts implements a thin, read-only, single-mount virtual
// filesystem projecting an explicit list of host font files (discovered via
// NDK <android/system_fonts.h>) into a flat guest directory without traversing
// non-readable host parent directories (such as Android 12+ /data/fonts/files
// with mode 0771) and without keeping resident host file descriptors open.
package hostfonts

import (
	"slices"
	"strings"

	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/context"
	"gvisor.dev/gvisor/pkg/errors/linuxerr"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/kernfs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

// Name is the internal VFS filesystem name registered with the kernel.
const Name = "hostfonts"

// FontEntry describes a single host regular font file projected as a top-level
// read-only entry in a hostfonts mount.
//
// +stateify savable
type FontEntry struct {
	Name        string
	HostPath    string
	Size        uint64
	ModTimeNsec int64
}

// InternalFilesystemOptions configures a hostfonts mount via
// vfs.GetFilesystemOptions.InternalData.
//
// +stateify savable
type InternalFilesystemOptions struct {
	Entries []FontEntry
}

// FilesystemType implements vfs.FilesystemType.
//
// +stateify savable
type FilesystemType struct{}

// Name implements vfs.FilesystemType.Name.
func (*FilesystemType) Name() string { return Name }

// Release implements vfs.FilesystemType.Release.
func (*FilesystemType) Release(context.Context) {}

// GetFilesystem implements vfs.FilesystemType.GetFilesystem.
func (ft *FilesystemType) GetFilesystem(
	ctx context.Context,
	vfsObj *vfs.VirtualFilesystem,
	creds *auth.Credentials,
	_ string,
	opts vfs.GetFilesystemOptions,
) (*vfs.Filesystem, *vfs.Dentry, error) {
	iopts, ok := opts.InternalData.(InternalFilesystemOptions)
	if !ok {
		return nil, nil, linuxerr.EINVAL
	}
	normalized, err := validateAndSortEntries(iopts.Entries)
	if err != nil {
		return nil, nil, err
	}
	minor, err := vfsObj.GetAnonBlockDevMinor()
	if err != nil {
		return nil, nil, err
	}
	fs := &filesystem{minor: minor}
	fs.VFSFilesystem().Init(vfsObj, ft, fs)
	root := fs.newRoot(ctx, creds, normalized)
	var dentry kernfs.Dentry
	dentry.InitRoot(&fs.Filesystem, root)
	return fs.VFSFilesystem(), dentry.VFSDentry(), nil
}

func validateAndSortEntries(in []FontEntry) ([]FontEntry, error) {
	seen := make(map[string]struct{}, len(in))
	out := make([]FontEntry, 0, len(in))
	for _, entry := range in {
		if entry.Name == "" ||
			entry.Name == "." ||
			entry.Name == ".." ||
			strings.ContainsAny(entry.Name, "/\x00") ||
			entry.HostPath == "" ||
			strings.ContainsRune(entry.HostPath, 0) {
			return nil, linuxerr.EINVAL
		}
		if _, dup := seen[entry.Name]; dup {
			return nil, linuxerr.EEXIST
		}
		seen[entry.Name] = struct{}{}
		out = append(out, entry)
	}
	slices.SortFunc(out, func(a, b FontEntry) int {
		return strings.Compare(a.Name, b.Name)
	})
	return out, nil
}

// +stateify savable
type filesystem struct {
	kernfs.Filesystem
	minor uint32
}

func (fs *filesystem) Release(ctx context.Context) {
	fs.VFSFilesystem().VirtualFilesystem().PutAnonBlockDevMinor(fs.minor)
	fs.Filesystem.Release(ctx)
}

func (*filesystem) MountOptions() string { return "ro" }

// +stateify savable
type rootDir struct {
	kernfs.InodeAlwaysValid
	kernfs.InodeAttrs
	kernfs.InodeDirectoryNoNewChildren
	kernfs.InodeNoStatFS
	kernfs.InodeNotAnonymous
	kernfs.InodeNotSymlink
	kernfs.InodeNoopRefCount
	kernfs.InodeWatches
	kernfs.OrderedChildren
	kernfs.InodeFSOwned

	locks   vfs.FileLocks
	entries []*fontInode
	byName  map[string]*fontInode
}

var _ kernfs.Inode = (*rootDir)(nil)

func (fs *filesystem) newRoot(ctx context.Context, creds *auth.Credentials, entries []FontEntry) *rootDir {
	root := &rootDir{
		entries: make([]*fontInode, 0, len(entries)),
		byName:  make(map[string]*fontInode, len(entries)),
	}
	root.InodeAttrs.Init(ctx, creds, linux.UNNAMED_MAJOR, fs.minor, fs.NextIno(), linux.ModeDirectory|0o555)
	root.OrderedChildren.Init(kernfs.OrderedChildrenOptions{})
	for _, entry := range entries {
		inode := &fontInode{
			name:        entry.Name,
			hostPath:    entry.HostPath,
			size:        entry.Size,
			modTimeNsec: entry.ModTimeNsec,
		}
		inode.Init(ctx, creds, linux.UNNAMED_MAJOR, fs.minor, fs.NextIno(), linux.ModeRegular|0o444)
		root.entries = append(root.entries, inode)
		root.byName[entry.Name] = inode
	}
	return root
}

func (*rootDir) SetStat(context.Context, *vfs.Filesystem, *auth.Credentials, vfs.SetStatOptions) error {
	return linuxerr.EROFS
}

func (d *rootDir) Lookup(_ context.Context, name string) (kernfs.Inode, error) {
	inode, ok := d.byName[name]
	if !ok {
		return nil, linuxerr.ENOENT
	}
	return inode, nil
}

func (d *rootDir) IterDirents(_ context.Context, _ *vfs.Mount, cb vfs.IterDirentsCallback, offset, relOffset int64) (int64, error) {
	for i := relOffset; i < int64(len(d.entries)); i++ {
		e := d.entries[i]
		if err := cb.Handle(vfs.Dirent{
			Name:    e.name,
			Type:    linux.DT_REG,
			Ino:     e.Ino(),
			NextOff: offset + 1,
		}); err != nil {
			return offset, err
		}
		offset++
	}
	return offset, nil
}

func (d *rootDir) Open(_ context.Context, rp *vfs.ResolvingPath, dnt *kernfs.Dentry, opts vfs.OpenOptions) (*vfs.FileDescription, error) {
	fd, err := kernfs.NewGenericDirectoryFD(rp.Mount(), dnt, rp.Credentials(), &d.OrderedChildren, &d.locks, &opts, kernfs.GenericDirectoryFDOptions{
		SeekEnd: kernfs.SeekEndZero,
	})
	if err != nil {
		return nil, err
	}
	return fd.VFSFileDescription(), nil
}
