//go:build linux || android

package appfs

import (
	"path/filepath"
	"strings"

	"golang.org/x/sys/unix"
)

func (f *File) validName(name string) bool {
	return name != "" && name != "." && name != ".." && !strings.ContainsAny(name, "/\x00")
}

// hidden reports the private l2s directory. Mounts never resolve into it and
// its contents are not directories reachable by name, so only this entry needs
// hiding.
func (f *File) hidden(name string) bool {
	return f.id == f.fs.linkParent && name == filepath.Base(f.fs.linkRoot)
}

// lookupEntryLocked keeps the actual name pinned separately from an l2s
// backing inode. That prevents inode-number reuse from defeating revalidation.
func (f *File) lookupEntryLocked(name string) (*File, *File, error) {
	if !f.validName(name) {
		return nil, nil, unix.EINVAL
	}
	if f.hidden(name) {
		return nil, nil, unix.ENOENT
	}
	fd, err := unix.Openat(f.FD(), name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, nil, err
	}
	entry, err := f.fs.newFile(fd, f.readonly)
	if err != nil {
		return nil, nil, err
	}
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
	row, err := f.fs.store.findObject(filepath.Base(target))
	if err != nil || filepath.Clean(target) != f.fs.body(row) {
		entry.Close()
		if err == nil {
			err = unix.EIO
		}
		return nil, nil, err
	}
	fd, err = unix.Open(target, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		entry.Close()
		return nil, nil, err
	}
	child, err := f.fs.newFile(fd, f.readonly)
	if err != nil {
		entry.Close()
		return nil, nil, err
	}
	if child.id != row.id {
		child.Close()
		entry.Close()
		return nil, nil, unix.ESTALE
	}
	child.alias = true
	return child, entry, nil
}

func (f *File) lookupLocked(name string) (*File, error) {
	child, entry, err := f.lookupEntryLocked(name)
	if entry != nil && entry != child {
		entry.Close()
	}
	return child, err
}

// Lookup pins the entry under its parent's name lease. It does not expose
// mutable child attributes: Stat/Open and the other inode operations coordinate
// that inode before using them. A managed alias stays counted while its parent
// is locked, so another name operation cannot retire its backing entry.
func (f *File) Lookup(name string) (*File, error) {
	if !f.validName(name) {
		return nil, unix.EINVAL
	}
	var child *File
	err := f.access(false, unix.S_IXUSR, func() error {
		var err error
		child, err = f.lookupLocked(name)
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

// access tries the normal operation first. Only a denied operation on an
// App-owned inode with missing owner bits enters the exclusive DAC scope.
