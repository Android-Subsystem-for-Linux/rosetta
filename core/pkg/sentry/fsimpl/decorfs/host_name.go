//go:build linux || android

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/fsutil"
	"gvisor.dev/gvisor/pkg/hostcompat"
)

type hostDirent struct {
	Name string
	Dev  uint64
	Ino  uint64
	Type uint8
}

// ReadDir borrows a readable FD whose offset the caller serializes. It enumerates
// under the directory's name lease. Ordinary entries take
// their identity and type from one host statx; only symlinks may be l2s
// aliases and go through the full lookup.
func (f *hostFile) ReadDir(fd int) ([]hostDirent, error) {
	var entries []hostDirent
	err := f.access(false, unix.S_IXUSR, func() error {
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
		entries = make([]hostDirent, 0, len(names))
		for _, name := range names {
			if f.hidden(name) {
				continue
			}
			var stat unix.Statx_t
			err := hostcompat.Statx(fd, name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
			if err == unix.ENOENT {
				continue // Directory enumeration is a snapshot, not a namespace lock.
			}
			if err != nil {
				return err
			}
			id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
			fileType := uint32(stat.Mode) & unix.S_IFMT
			if fileType == unix.S_IFLNK {
				child, err := f.lookupLocked(name, nil)
				if err == unix.ENOENT {
					continue
				}
				if err != nil {
					return err
				}
				id, fileType = child.id, child.fileType
				child.Close()
			}
			entries = append(entries, hostDirent{Name: name, Dev: id.dev, Ino: id.ino, Type: uint8(fileType >> 12)})
		}
		return nil
	})
	if err != nil {
		return nil, err
	}
	return entries, nil
}

func (f *hostFile) Link(target *hostFile, name string) (*hostFile, error) {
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
func (f *hostFile) rawStatPath(path string, stat *unix.Statx_t) error {
	if err := hostcompat.Statx(unix.AT_FDCWD, path, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, stat); err != nil {
		return err
	}
	if f.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
		return unix.ESTALE
	}
	return nil
}

// removeNameLocked compensates a native link only if its real inode matches.
func (f *hostFile) removeNameLocked(name string, id fileID) (bool, error) {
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

func (f *hostFile) Unlink(name string, flags uint32) error {
	return f.unlink(name, flags, nil)
}

// UnlinkIfSame compensates creation only while the name still denotes the
// original inode. A concurrent replacement must never become cleanup data.
func (f *hostFile) UnlinkIfSame(name string, dev, ino uint64) error {
	if ino == 0 {
		return unix.EINVAL
	}
	expected := fileID{dev, ino}
	return f.unlink(name, 0, &expected)
}

func (f *hostFile) unlink(name string, flags uint32, expected *fileID) error {
	if f.readonly {
		return unix.EROFS
	}
	if flags&^uint32(unix.AT_REMOVEDIR) != 0 {
		return unix.EINVAL
	}
	entry := nameRef{parent: f, name: name}
	unlock, err := f.fs.lockNames(true, false, nil, &entry)
	if err != nil {
		return err
	}
	release := releaseOnce(unlock)
	if entry.file == nil {
		release()
		return unix.ENOENT
	}
	if expected != nil && entry.file.id != *expected {
		release()
		return unix.ESTALE
	}
	var op *operation
	var row linkCount
	if entry.file.alias {
		var found bool
		row, found, err = f.fs.store.findLink(entry.file.id)
		if err != nil {
			release()
			return err
		}
		if !found {
			release()
			return unix.EIO
		}
		location, err := f.operationName(name, entry.entry)
		if err != nil {
			release()
			return err
		}
		op = &operation{Kind: operationRemove, Target: location, Object: row.object, Original: row.id, Count: row.count}
		if err := op.start(f.fs, f, entry.file); err != nil {
			release()
			return err
		}
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Unlinkat(f.FD(), name, int(flags)) })
	if op == nil {
		release()
		return err
	}
	if err != nil {
		release()
		return f.fs.failure(err, op.abandon(f.fs))
	}
	f.fs.step("name-removed", op)
	remaining := row.count - 1
	if err := f.fs.store.changeLink(row.id, row, remaining); err != nil {
		release()
		return f.fs.failure(err, op.abandon(f.fs))
	}
	if remaining == 0 {
		if err := op.cleanupBody(f.fs); err != nil {
			release()
			return f.fs.failure(err, op.abandon(f.fs))
		}
	}
	err = op.done(f.fs)
	release()
	if err != nil {
		return f.fs.failure(err)
	}
	return nil
}

func (f *hostFile) Rename(oldName string, newParent *hostFile, newName string, flags uint32) error {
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
	unlock, err := f.fs.lockNames(true, true, nil, &source, &target)
	if err != nil {
		return err
	}
	release := releaseOnce(unlock)
	if source.file == nil {
		release()
		return unix.ENOENT
	}
	if target.file != nil && flags&unix.RENAME_NOREPLACE != 0 {
		release()
		return unix.EEXIST
	}
	if target.file != nil && source.file.id == target.file.id && flags == 0 {
		release()
		return nil
	}
	var op *operation
	var row linkCount
	if target.file != nil && target.file.alias && flags&unix.RENAME_EXCHANGE == 0 {
		var found bool
		row, found, err = f.fs.store.findLink(target.file.id)
		if err != nil {
			release()
			return err
		}
		if !found {
			release()
			return unix.EIO
		}
		from, err := f.operationName(oldName, source.entry)
		if err != nil {
			release()
			return err
		}
		to, err := dest.operationName(newName, target.entry)
		if err != nil {
			release()
			return err
		}
		op = &operation{Kind: operationRename, Source: from, Target: to, Object: row.object, Original: row.id, Count: row.count}
		if err := op.start(f.fs, f, dest, source.file, target.file); err != nil {
			release()
			return err
		}
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return dest.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Renameat2(f.FD(), oldName, dest.FD(), newName, uint(flags)) })
	})
	if op == nil {
		release()
		return err
	}
	if err != nil {
		release()
		return f.fs.failure(err, op.abandon(f.fs))
	}
	f.fs.step("name-replaced", op)
	remaining := row.count - 1
	if err := f.fs.store.changeLink(row.id, row, remaining); err != nil {
		release()
		return f.fs.failure(err, op.abandon(f.fs))
	}
	if remaining == 0 {
		if err := op.cleanupBody(f.fs); err != nil {
			release()
			return f.fs.failure(err, op.abandon(f.fs))
		}
	}
	err = op.done(f.fs)
	release()
	if err != nil {
		return f.fs.failure(err)
	}
	return nil
}
