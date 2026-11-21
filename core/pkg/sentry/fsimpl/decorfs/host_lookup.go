//go:build linux || android

package decorfs

import (
	"path/filepath"
	"strings"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/hostcompat"
)

func (f *hostFile) validName(name string) bool {
	return name != "" && name != "." && name != ".." && !strings.ContainsAny(name, "/\x00")
}

// hidden reports the private l2s directory. Mounts never resolve into it and
// its contents are not directories reachable by name, so only this entry needs
// hiding.
func (f *hostFile) hidden(name string) bool {
	return f.id == f.fs.linkParent && name == filepath.Base(f.fs.linkRoot)
}

// lookupEntryLocked keeps the actual name pinned separately from an l2s
// backing inode. If stat is provided, it describes the resolved inode that
// lookup pins, even when that inode differs from the literal directory entry.
func (f *hostFile) lookupEntryLocked(name string, stat *unix.Statx_t) (*hostFile, *hostFile, error) {
	if !f.validName(name) {
		return nil, nil, unix.EINVAL
	}
	if f.hidden(name) || f.reserved(name) {
		return nil, nil, unix.ENOENT
	}
	fd, err := unix.Openat(f.FD(), name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err == unix.ENOENT && f.layer {
		entry, err := f.lookupWhiteoutLocked(name, stat)
		return entry, entry, err
	}
	if err != nil {
		return nil, nil, err
	}
	entry, err := f.fs.newFileWithStat(fd, f.readonly, stat)
	if err != nil {
		return nil, nil, err
	}
	entry.layer = f.layer
	if entry.fileType != unix.S_IFLNK {
		return entry, entry, nil
	}
	target, err := f.readlinkFD(entry.FD())
	if err != nil {
		entry.Close()
		return nil, nil, err
	}
	if !f.fs.private(target) {
		return entry, entry, nil
	}
	index, managed := f.fs.bodyIndex(target)
	if !managed {
		entry.Close()
		return nil, nil, unix.EIO
	}
	fd, err = unix.Open(target, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		entry.Close()
		return nil, nil, err
	}
	child, err := f.fs.newFileWithStat(fd, f.readonly, stat)
	if err != nil {
		entry.Close()
		return nil, nil, err
	}
	// The body's own identity must hash to the bucket directory holding it, so a
	// stale or forged alias cannot borrow another inode's metadata.
	if child.id.bucket() != index {
		child.Close()
		entry.Close()
		return nil, nil, unix.ESTALE
	}
	child.alias, child.layer = true, f.layer
	return child, entry, nil
}

func (f *hostFile) lookupLocked(name string, stat *unix.Statx_t) (*hostFile, error) {
	child, entry, err := f.lookupEntryLocked(name, stat)
	if entry != nil && entry != child {
		entry.Close()
	}
	return child, err
}

// Lookup pins the entry in an observation of its parent's bucket. It does not
// expose mutable child attributes: Stat/Open and the other inode operations
// coordinate that inode before using them. A managed alias stays counted while
// no writer holds its parent, so a name operation cannot retire its backing
// entry unseen.
func (f *hostFile) Lookup(name string) (*hostFile, error) {
	if !f.validName(name) {
		return nil, unix.EINVAL
	}
	var child *hostFile
	err := f.observeAccess(unix.S_IXUSR, func() error {
		if child != nil {
			child.Close()
		}
		var err error
		child, err = f.lookupLocked(name, nil)
		return err
	})
	if err != nil {
		if child != nil {
			child.Close()
		}
		return nil, err
	}
	return child, nil
}

// revalidateChild borrows the cached inode's pinned identity. A matching
// ordinary name needs one statx in an observation of the parent and child
// buckets. Replacement identities are only used to invalidate the VFS cache,
// never to return attrs.
func (f *hostFile) revalidateChild(name string, cached *hostFile, stat *unix.Statx_t) error {
	if f.hidden(name) || f.reserved(name) {
		return unix.ENOENT
	}
	if cached != nil {
		err := f.fs.observe(func() error {
			var err error
			if cached.alias || cached.fileType == unix.S_IFLNK {
				err = f.statResolvedChildLocked(name, stat)
			} else {
				err = hostcompat.Statx(f.FD(), cached.hostName(name), unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS|unix.STATX_BTIME, stat)
				if err == nil && uint32(stat.Mode)&unix.S_IFMT == unix.S_IFLNK {
					err = f.statResolvedChildLocked(name, stat)
				}
			}
			if err == nil && cached.id == (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
				err = cached.applyStatAttributes(stat)
			}
			return err
		}, f, cached)
		if err != unix.EACCES && err != unix.EPERM {
			return err
		}
	}
	// An unpinned child is stat'ed in its own observation after lookup, and a
	// denied search goes through Lookup's temporary permissions.
	file, err := f.Lookup(name)
	if err != nil {
		return err
	}
	defer file.Close()
	return file.Stat(file.FD(), stat)
}

func (f *hostFile) statResolvedChildLocked(name string, stat *unix.Statx_t) error {
	file, err := f.lookupLocked(name, stat)
	if err != nil {
		return err
	}
	file.Close()
	return nil
}
