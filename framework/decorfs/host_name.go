//go:build linux || android

package decorfs

import (
	"errors"
	"os"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs/internal/statx"
	"golang.org/x/sys/unix"
)

type HostDirent struct {
	Name string
	Dev  uint64
	Ino  uint64
	Type uint8
}

// ReadDir borrows a readable FD whose offset the caller serializes. Ordinary
// entries use d_ino and d_type straight from getdents64 without per-entry
// statx; only symlinks inspect their target to resolve managed l2s aliases.
func (f *HostFile) ReadDir(fd int) ([]HostDirent, error) {
	type rawEntry struct {
		name  string
		ino   uint64
		dType uint8
	}
	var raw []rawEntry
	if err := forEachDirent(fd, func(ino uint64, dType uint8, name string) {
		raw = append(raw, rawEntry{name: name, ino: ino, dType: dType})
	}); err != nil {
		return nil, err
	}
	entries := make([]HostDirent, 0, len(raw))
	for _, item := range raw {
		if f.hidden(item.name) {
			continue
		}
		if item.dType != unix.DT_LNK && item.dType != unix.DT_UNKNOWN {
			entries = append(entries, HostDirent{Name: item.name, Dev: f.id.dev, Ino: item.ino, Type: item.dType})
			continue
		}
		entry, ok, err := f.readDirEntry(fd, item.name, item.ino, item.dType)
		if err != nil {
			return nil, err
		}
		if ok {
			entries = append(entries, entry)
		}
	}
	return entries, nil
}

func (f *HostFile) readDirEntry(fd int, name string, ino uint64, dType uint8) (HostDirent, bool, error) {
	if dType == unix.DT_UNKNOWN {
		var stat unix.Statx_t
		err := f.access(unix.S_IXUSR, func() error {
			return statx.Statx(fd, name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
		})
		if errors.Is(err, unix.ENOENT) {
			return HostDirent{}, false, nil
		}
		if err != nil {
			return HostDirent{}, false, err
		}
		dType = uint8((uint32(stat.Mode) & unix.S_IFMT) >> 12)
		ino = stat.Ino
		if dType != unix.DT_LNK {
			return HostDirent{Name: name, Dev: unix.Mkdev(stat.Dev_major, stat.Dev_minor), Ino: ino, Type: dType}, true, nil
		}
	}
	var target string
	err := f.access(unix.S_IXUSR, func() error {
		var rlErr error
		target, rlErr = readlinkAt(fd, name)
		return rlErr
	})
	if errors.Is(err, unix.ENOENT) {
		return HostDirent{}, false, nil
	}
	if err != nil {
		return HostDirent{}, false, err
	}
	if !f.fs.private(target) {
		return HostDirent{Name: name, Dev: f.id.dev, Ino: ino, Type: unix.DT_LNK}, true, nil
	}
	index, managed := f.fs.bodyIndex(target)
	if !managed {
		return HostDirent{}, false, unix.EIO
	}
	var stat unix.Statx_t
	if err := statx.Statx(unix.AT_FDCWD, target, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
		if errors.Is(err, unix.ENOENT) {
			return HostDirent{}, false, nil
		}
		return HostDirent{}, false, err
	}
	bodyID := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	if bodyID.bucket() != index {
		return HostDirent{}, false, unix.ESTALE
	}
	return HostDirent{Name: name, Dev: bodyID.dev, Ino: bodyID.ino, Type: uint8((uint32(stat.Mode) & unix.S_IFMT) >> 12)}, true, nil
}

func (f *HostFile) rawStatPath(path string, stat *unix.Statx_t) error {
	if err := statx.Statx(unix.AT_FDCWD, path, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, stat); err != nil {
		return err
	}
	if f.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
		return unix.ESTALE
	}
	return nil
}

func (f *HostFile) Unlink(name string, flags uint32) error {
	return f.unlink(name, flags, nil)
}

// RemoveAll removes the entry name and everything below it through Unlink, so
// l2s names release their counts and backing objects. A missing name is not an
// error.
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
// original inode.
func (f *HostFile) UnlinkIfSame(name string, dev, ino uint64, flags uint32) error {
	if ino == 0 {
		return unix.EINVAL
	}
	expected := fileID{dev, ino}
	return f.unlink(name, flags, &expected)
}

func (f *HostFile) unlink(name string, flags uint32, expected *fileID) error {
	if f.readonly {
		return unix.EROFS
	}
	if flags&^uint32(unix.AT_REMOVEDIR) != 0 {
		return unix.EINVAL
	}
	if !f.validName(name) || f.hidden(name) {
		return unix.EINVAL
	}
	if flags&unix.AT_REMOVEDIR != 0 && expected == nil {
		return f.access(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(f.FD(), name, int(flags))
		})
	}
	for {
		if err := f.fs.waitL2SConvert(); err != nil {
			return err
		}
		retry, err := f.unlinkOnce(name, flags, expected)
		if retry {
			continue
		}
		return err
	}
}

// unlinkOnce holds the parent directory's exclusive bucket lease across statx
// and unlinkat so a concurrent Link or Rename cannot replace name with a
// managed l2s alias or another inode between inspection and removal.
func (f *HostFile) unlinkOnce(name string, flags uint32, expected *fileID) (bool, error) {
	unlock, err := f.fs.lockBuckets(true, f.id.bucket())
	if err != nil {
		return false, err
	}
	var stat unix.Statx_t
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		return statx.Statx(f.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
	})
	if err != nil {
		unlock()
		return false, err
	}
	if uint32(stat.Mode)&unix.S_IFMT == unix.S_IFLNK {
		var target string
		rlErr := f.tryAccessLocked(unix.S_IXUSR, func() error {
			var err error
			target, err = readlinkAt(f.FD(), name)
			return err
		})
		if errors.Is(rlErr, unix.ENOENT) {
			unlock()
			return false, unix.ENOENT
		}
		if rlErr != nil && !errors.Is(rlErr, unix.EINVAL) {
			unlock()
			return false, rlErr
		}
		if rlErr == nil && f.fs.private(target) {
			unlock()
			return f.unlinkManagedAlias(name, target, flags, expected)
		}
	}
	childID := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	if expected != nil && childID != *expected {
		unlock()
		return false, unix.ESTALE
	}
	if stat.Nlink > 1 {
		// Serialize multi-hardlink native unlinks with concurrent l2s
		// conversion so removing a native link never decrements an l2s count.
		unlock()
		return f.unlinkNativeHardlink(name, flags, childID)
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Unlinkat(f.FD(), name, int(flags))
	})
	unlock()
	return false, err
}

func (f *HostFile) unlinkNativeHardlink(name string, flags uint32, childID fileID) (bool, error) {
	unlock, err := f.fs.lockBuckets(true, f.id.bucket(), childID.bucket())
	if err != nil {
		return false, err
	}
	defer unlock()
	var stat unix.Statx_t
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		return statx.Statx(f.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
	})
	if err != nil {
		return false, err
	}
	currentID := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	if uint32(stat.Mode)&unix.S_IFMT == unix.S_IFLNK || currentID != childID {
		return true, nil
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Unlinkat(f.FD(), name, int(flags))
	})
	if err != nil {
		return false, err
	}
	f.fs.store.state.bumpAttr(childID.bucket())
	return false, nil
}

func (f *HostFile) unlinkManagedAlias(name, target string, flags uint32, expected *fileID) (bool, error) {
	bucket, managed := f.fs.bodyIndex(target)
	if !managed {
		return false, unix.EIO
	}
	unlock, err := f.fs.lockBuckets(true, f.id.bucket(), bucket)
	if err != nil {
		return false, err
	}
	defer unlock()

	var currentTarget string
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		var rlErr error
		currentTarget, rlErr = readlinkAt(f.FD(), name)
		return rlErr
	})
	if errors.Is(err, unix.ENOENT) {
		return false, unix.ENOENT
	}
	if errors.Is(err, unix.EINVAL) || (err == nil && currentTarget != target) {
		return true, nil
	}
	if err != nil {
		return false, err
	}
	var bodyStat unix.Statx_t
	if err := statx.Statx(unix.AT_FDCWD, target, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &bodyStat); err != nil {
		return false, err
	}
	bodyID := fileID{unix.Mkdev(bodyStat.Dev_major, bodyStat.Dev_minor), bodyStat.Ino}
	if bodyID.bucket() != bucket {
		return false, unix.ESTALE
	}
	if expected != nil && bodyID != *expected {
		return false, unix.ESTALE
	}
	row, found, err := f.fs.store.findLink(bodyID)
	if err != nil {
		return false, err
	}
	if !found {
		return false, unix.EIO
	}
	f.fs.store.state.bumpAttr(bucket)
	if err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Unlinkat(f.FD(), name, int(flags))
	}); err != nil {
		return false, err
	}
	return false, f.fs.decrementLinkLocked(row)
}

func (fs *Host) decrementLinkLocked(row linkCount) error {
	remaining := row.count - 1
	if err := fs.store.changeLink(row.id, row, remaining); err != nil {
		return err
	}
	if remaining == 0 {
		if err := os.Remove(fs.body(row)); err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
	}
	return nil
}

func (f *HostFile) renameAt(oldName string, dest *HostFile, newName string, flags uint32) error {
	f.fs.store.state.bumpRenameEpoch()
	defer f.fs.store.state.bumpRenameEpoch()
	return unix.Renameat2(f.FD(), oldName, dest.FD(), newName, uint(flags))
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
	if !f.validName(oldName) || f.hidden(oldName) || !dest.validName(newName) || dest.hidden(newName) {
		return unix.EINVAL
	}
	if flags&unix.RENAME_EXCHANGE != 0 {
		if err := f.fs.waitL2SConvert(); err != nil {
			return err
		}
		unlock, err := f.fs.lockBuckets(true, f.id.bucket(), dest.id.bucket())
		if err != nil {
			return err
		}
		defer unlock()
		return f.tryAccessTwoLocked(dest, func() error {
			return f.renameAt(oldName, dest, newName, flags)
		})
	}
	for {
		if err := f.fs.waitL2SConvert(); err != nil {
			return err
		}
		retry, err := f.renameOnce(oldName, dest, newName, flags)
		if retry {
			continue
		}
		return err
	}
}

// renameOnce holds both parent directories' exclusive bucket leases across
// destination inspection and renameat2 so a concurrent Link or Rename cannot
// introduce or swap a managed l2s alias at dest/newName without updating its
// link count.
func (f *HostFile) renameOnce(oldName string, dest *HostFile, newName string, flags uint32) (bool, error) {
	unlock, err := f.fs.lockBuckets(true, f.id.bucket(), dest.id.bucket())
	if err != nil {
		return false, err
	}
	var targetStat unix.Statx_t
	targetErr := dest.tryAccessLocked(unix.S_IXUSR, func() error {
		return statx.Statx(dest.FD(), newName, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &targetStat)
	})
	if targetErr != nil && !errors.Is(targetErr, unix.ENOENT) {
		unlock()
		return false, targetErr
	}
	if errors.Is(targetErr, unix.ENOENT) {
		err = f.tryAccessTwoLocked(dest, func() error {
			return f.renameAt(oldName, dest, newName, flags|unix.RENAME_NOREPLACE)
		})
		unlock()
		if errors.Is(err, unix.EEXIST) && flags&unix.RENAME_NOREPLACE == 0 {
			return true, nil
		}
		return false, err
	}
	if flags&unix.RENAME_NOREPLACE != 0 {
		unlock()
		return false, unix.EEXIST
	}
	if f.id == dest.id && oldName == newName {
		unlock()
		return false, nil
	}
	if uint32(targetStat.Mode)&unix.S_IFMT == unix.S_IFLNK {
		var destTarget string
		rlErr := dest.tryAccessLocked(unix.S_IXUSR, func() error {
			var err error
			destTarget, err = readlinkAt(dest.FD(), newName)
			return err
		})
		if errors.Is(rlErr, unix.ENOENT) {
			unlock()
			return true, nil
		}
		if rlErr != nil && !errors.Is(rlErr, unix.EINVAL) {
			unlock()
			return false, rlErr
		}
		if rlErr == nil && f.fs.private(destTarget) {
			unlock()
			return f.renameOverManagedAlias(oldName, dest, newName, destTarget, flags)
		}
	}
	targetID := fileID{unix.Mkdev(targetStat.Dev_major, targetStat.Dev_minor), targetStat.Ino}
	if targetStat.Nlink > 1 {
		unlock()
		return f.renameOverNativeHardlink(oldName, dest, newName, targetID)
	}
	err = f.tryAccessTwoLocked(dest, func() error {
		return f.renameAt(oldName, dest, newName, flags)
	})
	unlock()
	return false, err
}

func (f *HostFile) renameOverNativeHardlink(oldName string, dest *HostFile, newName string, targetID fileID) (bool, error) {
	unlock, err := f.fs.lockBuckets(true, f.id.bucket(), dest.id.bucket(), targetID.bucket())
	if err != nil {
		return false, err
	}
	defer unlock()
	var stat unix.Statx_t
	err = dest.tryAccessLocked(unix.S_IXUSR, func() error {
		return statx.Statx(dest.FD(), newName, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
	})
	if errors.Is(err, unix.ENOENT) {
		return true, nil
	}
	if err != nil {
		return false, err
	}
	currentID := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	if uint32(stat.Mode)&unix.S_IFMT == unix.S_IFLNK || currentID != targetID {
		return true, nil
	}
	var src *HostFile
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		var lookupErr error
		src, lookupErr = f.lookupLocked(oldName, nil)
		return lookupErr
	})
	if err != nil {
		return false, err
	}
	sameInode := src.id == targetID
	src.Close()
	if sameInode {
		return false, nil
	}
	err = f.tryAccessTwoLocked(dest, func() error {
		return f.renameAt(oldName, dest, newName, 0)
	})
	if err != nil {
		return false, err
	}
	f.fs.store.state.bumpAttr(targetID.bucket())
	return false, nil
}

func (f *HostFile) renameOverManagedAlias(oldName string, dest *HostFile, newName, destTarget string, flags uint32) (bool, error) {
	targetBucket, managed := f.fs.bodyIndex(destTarget)
	if !managed {
		return false, unix.EIO
	}
	unlock, err := f.fs.lockBuckets(true, f.id.bucket(), dest.id.bucket(), targetBucket)
	if err != nil {
		return false, err
	}
	defer unlock()

	var currentTarget string
	err = dest.tryAccessLocked(unix.S_IXUSR, func() error {
		var rlErr error
		currentTarget, rlErr = readlinkAt(dest.FD(), newName)
		return rlErr
	})
	if errors.Is(err, unix.ENOENT) || errors.Is(err, unix.EINVAL) || (err == nil && currentTarget != destTarget) {
		return true, nil
	}
	if err != nil {
		return false, err
	}
	var bodyStat unix.Statx_t
	if err := statx.Statx(unix.AT_FDCWD, destTarget, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &bodyStat); err != nil {
		return false, err
	}
	targetID := fileID{unix.Mkdev(bodyStat.Dev_major, bodyStat.Dev_minor), bodyStat.Ino}
	if targetID.bucket() != targetBucket {
		return false, unix.ESTALE
	}
	var src *HostFile
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		var lookupErr error
		src, lookupErr = f.lookupLocked(oldName, nil)
		return lookupErr
	})
	if err != nil {
		return false, err
	}
	sameInode := src.id == targetID
	src.Close()
	if sameInode && flags == 0 {
		return false, nil
	}
	row, found, err := f.fs.store.findLink(targetID)
	if err != nil {
		return false, err
	}
	if !found {
		return false, unix.EIO
	}
	f.fs.store.state.bumpAttr(targetBucket)
	err = f.tryAccessTwoLocked(dest, func() error {
		return f.renameAt(oldName, dest, newName, flags)
	})
	if err != nil {
		return false, err
	}
	return false, f.fs.decrementLinkLocked(row)
}
