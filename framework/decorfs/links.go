//go:build linux || android

package decorfs

import (
	"crypto/rand"
	"encoding/hex"
	"errors"
	"os"
	"path/filepath"

	"github.com/Android-Subsystem-for-Linux/rosetta/framework/decorfs/internal/statx"
	"golang.org/x/sys/unix"
)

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
	if !f.validName(name) || f.hidden(name) {
		return nil, unix.EINVAL
	}
	// Fast path: native hardlink without bucket locks when permitted by host.
	nativeErr := f.access(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Linkat(unix.AT_FDCWD, f.fs.procPath(source.FD()), f.FD(), name, unix.AT_SYMLINK_FOLLOW)
	})
	if nativeErr == nil {
		source.BumpAttr()
		return f.Lookup(name)
	}
	if !errors.Is(nativeErr, unix.EPERM) && !errors.Is(nativeErr, unix.EACCES) && !errors.Is(nativeErr, unix.EOPNOTSUPP) {
		return nil, nativeErr
	}
	if source.readonly {
		return nil, nativeErr
	}
	var stat unix.Statx_t
	if statErr := source.rawStat(source.FD(), &stat); statErr != nil {
		return nil, statErr
	}
	if stat.Uid != f.fs.hostUID || stat.Nlink == 0 {
		return nil, nativeErr
	}
	for {
		// Common l2s path: source is already backed by a managed object.
		if child, handled, err := f.tryLinkExistingAlias(source, name); handled {
			return child, err
		}
		origin, err := source.sourceName()
		if err != nil {
			return nil, err
		}
		if origin == nil {
			continue // Another process converted source while we looked it up.
		}
		child, retry, err := f.convertAndLink(source, origin, name)
		origin.parent.Close()
		if retry {
			continue
		}
		return child, err
	}
}

func (f *HostFile) tryLinkExistingAlias(source *HostFile, name string) (*HostFile, bool, error) {
	unlock, err := f.fs.lockFiles(true, f, source)
	if err != nil {
		return nil, true, err
	}
	defer unlock()
	row, found, err := f.fs.store.findLink(source.id)
	if err != nil {
		return nil, true, err
	}
	if !found {
		return nil, false, nil
	}
	child, err := f.linkAliasLocked(row, name)
	return child, true, err
}

func (f *HostFile) convertAndLink(source *HostFile, origin *nameRef, name string) (*HostFile, bool, error) {
	releaseConvert, err := f.fs.lockL2SConvert()
	if err != nil {
		return nil, false, err
	}
	defer releaseConvert()

	unlock, err := f.fs.lockFiles(true, f, origin.parent, source)
	if err != nil {
		return nil, false, err
	}
	defer unlock()

	// Re-check whether a concurrent process converted source before we entered.
	if row, found, err := f.fs.store.findLink(source.id); err != nil {
		return nil, false, err
	} else if found {
		child, err := f.linkAliasLocked(row, name)
		return child, false, err
	}
	child, err := f.convertLinkLocked(source, origin, name)
	if errors.Is(err, unix.ESTALE) {
		return nil, true, nil
	}
	return child, false, err
}

func (f *HostFile) sourceName() (*nameRef, error) {
	for {
		var converted bool
		var path string
		err := f.fs.observe(func() error {
			var err error
			_, converted, err = f.fs.store.findLink(f.id)
			if err == nil && !converted {
				path, err = os.Readlink(f.fs.procPath(f.FD()))
			}
			return err
		}, f)
		if err != nil || converted {
			return nil, err
		}
		fd, err := unix.Open(filepath.Dir(path), unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		if err != nil {
			if errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ESTALE) {
				current, readErr := os.Readlink(f.fs.procPath(f.FD()))
				if readErr == nil && current != path {
					continue
				}
			}
			return nil, err
		}
		parent, err := f.fs.newFile(fd, f.readonly)
		if err != nil {
			return nil, err
		}
		name := filepath.Base(path)
		var stat unix.Statx_t
		err = parent.access(unix.S_IXUSR, func() error {
			return statx.Statx(parent.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
		})
		if err == nil && f.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
			err = unix.ESTALE
		}
		if err == nil {
			return &nameRef{parent: parent, name: name}, nil
		}
		parent.Close()
		if errors.Is(err, unix.ENOENT) || errors.Is(err, unix.ESTALE) {
			current, readErr := os.Readlink(f.fs.procPath(f.FD()))
			if readErr == nil && current != path {
				continue
			}
		}
		return nil, err
	}
}

func (f *HostFile) linkAliasLocked(row linkCount, name string) (*HostFile, error) {
	if row.count >= int64(^uint32(0))-1 {
		return nil, unix.EMLINK
	}
	f.fs.store.state.bumpAttr(row.id.bucket())
	if err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Symlinkat(f.fs.body(row), f.FD(), name)
	}); err != nil {
		return nil, err
	}
	if err := f.fs.store.changeLink(row.id, row, row.count+1); err != nil {
		_ = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(f.FD(), name, 0)
		})
		return nil, err
	}
	return f.linkResultLocked(name)
}

func (f *HostFile) linkResultLocked(name string) (*HostFile, error) {
	var child *HostFile
	err := f.tryAccessLocked(unix.S_IXUSR, func() error {
		var err error
		child, err = f.lookupLocked(name, nil)
		return err
	})
	if err != nil && child != nil {
		child.Close()
	}
	return child, err
}

func newObjectID() (string, error) {
	var raw [16]byte
	if _, err := rand.Read(raw[:]); err != nil {
		return "", err
	}
	return hex.EncodeToString(raw[:]), nil
}

// convertLinkLocked moves, rather than copies, the original inode into its
// bucket directory and replaces the source and target names with managed
// symlinks. Caller holds lockL2SConvert and the exclusive bucket leases of f,
// origin.parent, and source.
func (f *HostFile) convertLinkLocked(source *HostFile, origin *nameRef, name string) (*HostFile, error) {
	parent, oldName := origin.parent, origin.name
	var destStat unix.Statx_t
	destErr := f.tryAccessLocked(unix.S_IXUSR, func() error {
		return statx.Statx(f.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &destStat)
	})
	if destErr == nil {
		return nil, unix.EEXIST
	}
	if !errors.Is(destErr, unix.ENOENT) {
		return nil, destErr
	}
	var srcEntry *HostFile
	if err := parent.tryAccessLocked(unix.S_IXUSR, func() error {
		var lookupErr error
		srcEntry, lookupErr = parent.lookupLocked(oldName, nil)
		return lookupErr
	}); err != nil {
		return nil, err
	}
	validOrigin := srcEntry.id == source.id && !srcEntry.alias
	srcEntry.Close()
	if !validOrigin {
		return nil, unix.ESTALE
	}
	object, err := newObjectID()
	if err != nil {
		return nil, err
	}
	row := linkCount{object: object, id: source.id, count: 2}
	bodyPath := f.fs.body(row)
	f.fs.store.state.bumpAttr(source.id.bucket())

	if err := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Renameat2(parent.FD(), oldName, unix.AT_FDCWD, bodyPath, unix.RENAME_NOREPLACE)
	}); err != nil {
		return nil, err
	}
	rollbackMove := func(cause error) (*HostFile, error) {
		_ = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Renameat2(unix.AT_FDCWD, bodyPath, parent.FD(), oldName, unix.RENAME_NOREPLACE)
		})
		return nil, cause
	}
	if err := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Symlinkat(bodyPath, parent.FD(), oldName)
	}); err != nil {
		return rollbackMove(err)
	}
	if err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Symlinkat(bodyPath, f.FD(), name)
	}); err != nil {
		_ = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(parent.FD(), oldName, 0)
		})
		return rollbackMove(err)
	}
	if err := f.fs.store.insertLink(row.id, row); err != nil {
		_ = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(f.FD(), name, 0)
		})
		_ = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(parent.FD(), oldName, 0)
		})
		return rollbackMove(err)
	}
	return f.linkResultLocked(name)
}
