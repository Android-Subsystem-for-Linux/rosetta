//go:build linux || android

package decorfs

import (
	"errors"
	"os"
	"path/filepath"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/hostcompat"
)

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
			// Another link may have completed conversion after the native
			// attempt. Retry the normal counted-link branch, not the private
			// bucket directory as if it were an ordinary source parent.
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
			return hostcompat.Statx(parent.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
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
				continue // A rename/conversion changed the observed source name.
			}
		}
		return nil, err
	}
}

func (f *HostFile) linkAttempt(source *HostFile, name string, origin *nameRef) (*HostFile, error, bool) {
	dest := nameRef{parent: f, name: name}
	names := []*nameRef{&dest}
	if origin != nil {
		names = append(names, origin)
	}
	unlock, err := f.fs.lockNames(false, []*HostFile{source}, names...)
	if err != nil {
		return nil, err, false
	}
	defer unlock()
	if dest.file != nil {
		return nil, unix.EEXIST, false
	}
	// AT_EMPTY_PATH needs a host capability. The proc magic link fixes the
	// same inode without that capability, including an already-open socket.
	nativeLinked := false
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		err := unix.Linkat(unix.AT_FDCWD, f.fs.procPath(source.FD()), f.FD(), name, unix.AT_SYMLINK_FOLLOW)
		nativeLinked = err == nil
		return err
	})
	if err != nil && nativeLinked {
		_, cleanupErr := f.removeNameLocked(name, source.id)
		return nil, f.fs.failure(err, cleanupErr), false
	}
	if err == nil {
		child, err := f.linkResultLocked(name)
		return child, err, false
	}
	if !errors.Is(err, unix.EPERM) && !errors.Is(err, unix.EACCES) && !errors.Is(err, unix.EOPNOTSUPP) {
		return nil, err, false
	}
	if source.readonly {
		return nil, err, false
	}
	var stat unix.Statx_t
	if statErr := source.rawStat(source.FD(), &stat); statErr != nil {
		return nil, statErr, false
	}
	if stat.Uid != f.fs.hostUID || stat.Nlink == 0 {
		return nil, err, false
	}
	row, found, err := f.fs.store.findLink(source.id)
	if err != nil {
		return nil, err, false
	}
	if found {
		child, err := f.linkAliasLocked(row, name)
		return child, err, false
	}
	if origin == nil || origin.file == nil || origin.file.id != source.id || origin.file.alias {
		return nil, nil, true
	}
	child, err := f.convertLinkLocked(source, origin, name)
	return child, err, false
}

func (f *HostFile) linkAliasLocked(row linkCount, name string) (*HostFile, error) {
	if row.count >= int64(^uint32(0))-1 {
		return nil, unix.EMLINK
	}
	location, err := f.operationName(name, nil)
	if err != nil {
		return nil, err
	}
	op := &operation{Kind: operationAdd, Target: location, Object: row.object, Original: row.id, Count: row.count}
	if err := op.start(f.fs); err != nil {
		return nil, err
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Symlinkat(f.fs.body(row), f.FD(), name) })
	if err != nil {
		return nil, f.fs.failure(err, op.failLocked(f.fs, f))
	}
	f.fs.step("alias-created", op)
	if err := f.fs.store.changeLink(row.id, row, row.count+1); err != nil {
		return nil, f.fs.failure(err, op.failLocked(f.fs, f))
	}
	if err := op.done(f.fs); err != nil {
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

// convertLinkLocked moves, rather than copies, the original inode. Only this
// first conversion changes its host pathname; subsequent names point directly
// to the fixed backing file and use a single shared count row.
func (f *HostFile) convertLinkLocked(source *HostFile, origin *nameRef, name string) (*HostFile, error) {
	parent, oldName := origin.parent, origin.name
	if origin.file == nil || origin.file.id != source.id || origin.file.alias {
		return nil, unix.ESTALE
	}
	from, err := parent.operationName(oldName, origin.entry)
	if err != nil {
		return nil, err
	}
	to, err := f.operationName(name, nil)
	if err != nil {
		return nil, err
	}
	op := &operation{Kind: operationConvert, Source: from, Target: to, Original: source.id, Count: 2}
	if err := op.start(f.fs); err != nil {
		return nil, err
	}
	row := op.row()
	fail := func(cause error) (*HostFile, error) {
		return nil, f.fs.failure(cause, op.failLocked(f.fs, f, parent, source))
	}
	err = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Renameat2(parent.FD(), oldName, unix.AT_FDCWD, f.fs.body(row), unix.RENAME_NOREPLACE)
	})
	if err != nil {
		return fail(err)
	}
	f.fs.step("body-moved", op)
	err = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Symlinkat(f.fs.body(row), parent.FD(), oldName) })
	if err != nil {
		return fail(err)
	}
	f.fs.step("source-alias-created", op)
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { return unix.Symlinkat(f.fs.body(row), f.FD(), name) })
	if err != nil {
		return fail(err)
	}
	f.fs.step("target-alias-created", op)
	if err := f.fs.store.insertLink(row.id, row); err != nil {
		return fail(err)
	}
	if err := op.done(f.fs); err != nil {
		return nil, err
	}
	return f.linkResultLocked(name)
}

// rawStatPath is used only to validate a known local compensation target.
