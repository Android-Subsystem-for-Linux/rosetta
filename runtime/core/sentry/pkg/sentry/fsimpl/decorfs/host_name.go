//go:build linux || android

package decorfs

import (
	"errors"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fsutil"
	"gvisor.dev/gvisor/pkg/hostcompat"
)

type HostDirent struct {
	Name string
	Dev  uint64
	Ino  uint64
	Type uint8
}

// ReadDir borrows a readable FD whose offset the caller serializes. It
// enumerates in an observation of the directory's bucket. Ordinary entries take
// their identity and type from one host statx; only symlinks may be l2s
// aliases and go through the full lookup.
func (f *HostFile) ReadDir(fd int) ([]HostDirent, error) {
	var entries []HostDirent
	err := f.observeAccess(unix.S_IXUSR, func() error {
		if _, err := unix.Seek(fd, 0, unix.SEEK_SET); err != nil {
			return err
		}
		var names []string
		if err := fsutil.ForEachDirent(fd, func(_ uint64, _ int64, _ uint8, name string, _ uint16) {
			if name != "." && name != ".." {
				names = append(names, name)
			}
		}); err != nil {
			return err
		}
		entries = make([]HostDirent, 0, len(names))
		for _, name := range names {
			if f.hidden(name) {
				continue
			}
			var stat unix.Statx_t
			err := hostcompat.Statx(fd, name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
			if errors.Is(err, unix.ENOENT) {
				continue // Directory enumeration is a snapshot, not a namespace lock.
			}
			if err != nil {
				return err
			}
			id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
			fileType := uint32(stat.Mode) & unix.S_IFMT
			if fileType == unix.S_IFLNK {
				child, err := f.lookupLocked(name, nil)
				if errors.Is(err, unix.ENOENT) {
					continue
				}
				if err != nil {
					return err
				}
				id, fileType = child.id, child.fileType
				child.Close()
			}
			entries = append(entries, HostDirent{Name: name, Dev: id.dev, Ino: id.ino, Type: uint8(fileType >> 12)})
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return entries, nil
}

func (f *HostFile) Link(target *HostFile, name string) (*HostFile, error) {
	source := target
	if source == nil || source.fs != f.fs {
		return nil, unix.EXDEV
	}
	if f.readonly {
		return nil, unix.EROFS
	}
	if source.fileType == unix.S_IFDIR {
		return nil, unix.EPERM
	}
	var origin *nameRef
	defer func() {
		if origin != nil {
			origin.parent.Close()
		}
	}()
	for {
		result, err, needsName := f.linkAttempt(source, name, origin)
		if !needsName {
			return result, err
		}
		if origin != nil {
			origin.parent.Close()
			origin = nil
		}
		origin, err = source.sourceName()
		if err != nil {
			return nil, err
		}
	}
}

// sourceName locates a movable name; it is not a mount-root registration.
// Its parent joins the next complete lock set before any conversion occurs.
func (f *HostFile) rawStatPath(path string, stat *unix.Statx_t) error {
	if err := hostcompat.Statx(unix.AT_FDCWD, path, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, stat); err != nil {
		return err
	}
	if f.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
		return unix.ESTALE
	}
	return nil
}

// removeNameLocked compensates a native link only if its real inode matches.
func (f *HostFile) removeNameLocked(name string, id fileID) (bool, error) {
	removed := false
	err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		var stat unix.Statx_t
		if err := hostcompat.Statx(f.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
			return err
		}
		if id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
			return unix.ESTALE
		}
		err := unix.Unlinkat(f.FD(), name, 0)
		removed = err == nil
		return err
	})
	return removed, err
}

func (f *HostFile) Unlink(name string, flags uint32) error {
	return f.unlink(name, flags, nil)
}

// RemoveAll removes the entry name and everything below it through Unlink, so
// l2s names release their counts and backing objects; os.RemoveAll would leave
// those objects behind. A missing name is not an error.
func (f *HostFile) RemoveAll(name string) error {
	child, err := f.Lookup(name)
	if errors.Is(err, unix.ENOENT) {
		return nil
	}
	if err != nil {
		return err
	}
	var flags uint32
	if child.fileType == unix.S_IFDIR {
		flags = unix.AT_REMOVEDIR
		err = child.removeChildren()
	}
	child.Close()
	if err != nil {
		return err
	}
	if err := f.Unlink(name, flags); err != nil && !errors.Is(err, unix.ENOENT) {
		return err
	}
	return nil
}

func (f *HostFile) removeChildren() error {
	fd, err := f.Open(unix.O_RDONLY | unix.O_DIRECTORY)
	if err != nil {
		return err
	}
	entries, err := f.ReadDir(fd)
	_ = unix.Close(fd)
	if err != nil {
		return err
	}
	for _, entry := range entries {
		if err := f.RemoveAll(entry.Name); err != nil {
			return err
		}
	}
	return nil
}

// UnlinkIfSame compensates creation only while the name still denotes the
// original inode. A concurrent replacement must never become cleanup data.
func (f *HostFile) UnlinkIfSame(name string, dev, ino uint64) error {
	if ino == 0 {
		return unix.EINVAL
	}
	expected := fileID{dev, ino}
	return f.unlink(name, 0, &expected)
}

func (f *HostFile) unlink(name string, flags uint32, expected *fileID) error {
	if f.readonly {
		return unix.EROFS
	}
	if flags&^uint32(unix.AT_REMOVEDIR) != 0 {
		return unix.EINVAL
	}
	entry := nameRef{parent: f, name: name}
	unlock, err := f.fs.lockNames(false, nil, &entry)
	if err != nil {
		return err
	}
	defer unlock()
	if entry.file == nil {
		return unix.ENOENT
	}
	if expected != nil && entry.file.id != *expected {
		return unix.ESTALE
	}
	var op *operation
	var row linkCount
	if entry.file.alias {
		var found bool
		row, found, err = f.fs.store.findLink(entry.file.id)
		if err != nil {
			return err
		}
		if !found {
			return unix.EIO
		}
		location, err := f.operationName(name, entry.entry)
		if err != nil {
			return err
		}
		op = &operation{Kind: operationRemove, Target: location, Object: row.object, Original: row.id, Count: row.count}
		if err := op.start(f.fs); err != nil {
			return err
		}
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Unlinkat(f.FD(), name, int(flags)) })
	if op == nil {
		return err
	}
	if err != nil {
		return f.fs.failure(err, op.failLocked(f.fs, f))
	}
	f.fs.step("name-removed", op)
	remaining := row.count - 1
	if err := f.fs.store.changeLink(row.id, row, remaining); err != nil {
		return f.fs.failure(err, op.failLocked(f.fs, f))
	}
	if remaining == 0 {
		if err := op.cleanupBody(f.fs); err != nil {
			return f.fs.failure(err, op.failLocked(f.fs, f))
		}
	}
	return f.fs.failure(op.done(f.fs))
}

func (f *HostFile) Rename(oldName string, newParent *HostFile, newName string, flags uint32) error {
	dest := newParent
	if dest == nil || f.fs != dest.fs {
		return unix.EXDEV
	}
	if f.readonly || dest.readonly {
		return unix.EROFS
	}
	if flags&^uint32(unix.RENAME_EXCHANGE|unix.RENAME_NOREPLACE) != 0 || flags == unix.RENAME_EXCHANGE|unix.RENAME_NOREPLACE {
		return unix.EINVAL
	}
	source := nameRef{parent: f, name: oldName}
	target := nameRef{parent: dest, name: newName}
	unlock, err := f.fs.lockNames(true, nil, &source, &target)
	if err != nil {
		return err
	}
	defer unlock()
	if source.file == nil {
		return unix.ENOENT
	}
	if target.file != nil && flags&unix.RENAME_NOREPLACE != 0 {
		return unix.EEXIST
	}
	if target.file != nil && source.file.id == target.file.id && flags == 0 {
		return nil
	}
	var op *operation
	var row linkCount
	if target.file != nil && target.file.alias && flags&unix.RENAME_EXCHANGE == 0 {
		var found bool
		row, found, err = f.fs.store.findLink(target.file.id)
		if err != nil {
			return err
		}
		if !found {
			return unix.EIO
		}
		from, err := f.operationName(oldName, source.entry)
		if err != nil {
			return err
		}
		to, err := dest.operationName(newName, target.entry)
		if err != nil {
			return err
		}
		op = &operation{Kind: operationRename, Source: from, Target: to, Object: row.object, Original: row.id, Count: row.count}
		if err := op.start(f.fs); err != nil {
			return err
		}
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return dest.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Renameat2(f.FD(), oldName, dest.FD(), newName, uint(flags)) })
	})
	if op == nil {
		return err
	}
	if err != nil {
		return f.fs.failure(err, op.failLocked(f.fs, f, dest))
	}
	f.fs.step("name-replaced", op)
	remaining := row.count - 1
	if err := f.fs.store.changeLink(row.id, row, remaining); err != nil {
		return f.fs.failure(err, op.failLocked(f.fs, f, dest))
	}
	if remaining == 0 {
		if err := op.cleanupBody(f.fs); err != nil {
			return f.fs.failure(err, op.failLocked(f.fs, f, dest))
		}
	}
	return f.fs.failure(op.done(f.fs))
}
