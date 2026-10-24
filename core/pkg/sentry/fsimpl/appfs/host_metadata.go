//go:build linux || android

package appfs

import (
	"os"
	"sort"
	"strings"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fsutil"
)

func (f *File) supportedXattr(name string) bool {
	return strings.HasPrefix(name, "user.") || strings.HasPrefix(name, "trusted.") || name == linux.XATTR_SECURITY_CAPABILITY
}

func (f *File) GetXattr(name string, size uint64) (string, error) {
	if !f.supportedXattr(name) {
		return "", unix.EOPNOTSUPP
	}
	unlock, err := f.fs.lockFiles(false, f)
	if err != nil {
		return "", err
	}
	defer unlock()
	return f.fs.store.get(f.id, name, size)
}

func (f *File) manageable() error {
	if f.readonly {
		return unix.EROFS
	}
	var stat unix.Statx_t
	if err := f.rawStat(f.FD(), &stat); err != nil {
		return err
	}
	if stat.Uid != f.fs.hostUID || stat.Attributes&stat.Attributes_mask&(unix.STATX_ATTR_IMMUTABLE|unix.STATX_ATTR_APPEND) != 0 {
		return unix.EPERM
	}
	return nil
}

func (f *File) SetXattr(name, value string, flags uint32) error {
	if !f.supportedXattr(name) {
		return unix.EOPNOTSUPP
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return err
	}
	defer unlock()
	if err := f.manageable(); err != nil {
		return err
	}
	return f.fs.store.set(f.id, name, value, flags)
}

func (f *File) ListXattr(size uint64) ([]string, error) {
	unlock, err := f.fs.lockFiles(false, f)
	if err != nil {
		return nil, err
	}
	defer unlock()
	names, err := f.fs.store.list(f.id)
	if err != nil {
		return nil, err
	}
	sort.Strings(names)
	var length uint64
	for _, name := range names {
		length += uint64(len(name) + 1)
	}
	if size != 0 && length > size {
		return nil, unix.ERANGE
	}
	return names, nil
}

func (f *File) RemoveXattr(name string) error {
	if !f.supportedXattr(name) {
		return unix.EOPNOTSUPP
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return err
	}
	defer unlock()
	if err := f.manageable(); err != nil {
		return err
	}
	return f.fs.store.remove(f.id, name, false)
}

func (f *File) DropCapability() error {
	return f.fs.store.remove(f.id, linux.XATTR_SECURITY_CAPABILITY, true)
}

func (f *File) setOwner(uid, gid uint32) error {
	if err := f.manageable(); err != nil {
		return err
	}
	var stat unix.Statx_t
	if err := f.rawStat(f.FD(), &stat); err != nil {
		return err
	}
	defaultUID, defaultGID := stat.Uid, stat.Gid
	if defaultUID == f.fs.hostUID {
		defaultUID = 0
	}
	if defaultGID == f.fs.hostGID {
		defaultGID = 0
	}
	return f.fs.store.setOwner(f.id, uid, gid, defaultUID, defaultGID)
}

// SetStat applies native and virtual metadata changes and reports partial failures.
func (f *File) SetStat(stat *linux.Statx, clearPrivs bool) (uint32, error) {
	if f.readonly {
		return stat.Mask, unix.EROFS
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return stat.Mask, err
	}
	defer unlock()
	var failed uint32
	var failure error
	record := func(mask uint32, err error) {
		if err != nil {
			failed |= mask
			failure = err
		}
	}
	if stat.Mask&linux.STATX_MODE != 0 {
		err := f.chmodLocked(uint32(stat.Mode))
		if err == nil {
			var actual unix.Statx_t
			err = f.rawStat(f.FD(), &actual)
			if err == nil {
				stat.Mode = actual.Mode
			}
		}
		record(linux.STATX_MODE, err)
	}
	if stat.Mask&linux.STATX_SIZE != 0 {
		if err := f.DropCapability(); err != nil {
			return stat.Mask, err
		}
	}
	if stat.Mask&linux.STATX_SIZE != 0 {
		record(linux.STATX_SIZE, f.tryAccessLocked(unix.S_IWUSR, func() error {
			fd, err := f.openLocked(unix.O_WRONLY)
			if err != nil {
				return err
			}
			defer func() { _ = unix.Close(fd) }()
			return unix.Ftruncate(fd, int64(stat.Size))
		}))
	}
	if mask := stat.Mask & (linux.STATX_ATIME | linux.STATX_MTIME); mask != 0 {
		times := [2]unix.Timespec{{Nsec: unix.UTIME_OMIT}, {Nsec: unix.UTIME_OMIT}}
		if mask&linux.STATX_ATIME != 0 {
			times[0] = unix.Timespec{Sec: stat.Atime.Sec, Nsec: int64(stat.Atime.Nsec)}
		}
		if mask&linux.STATX_MTIME != 0 {
			times[1] = unix.Timespec{Sec: stat.Mtime.Sec, Nsec: int64(stat.Mtime.Nsec)}
		}
		path, flags := f.fs.procPath(f.FD()), 0
		if f.fileType == unix.S_IFLNK {
			path, err = os.Readlink(path)
			flags = unix.AT_SYMLINK_NOFOLLOW
		}
		if err == nil {
			err = fsutil.Utimensat(unix.AT_FDCWD, path, times, flags)
		}
		record(mask, err)
	}
	if mask := stat.Mask & (linux.STATX_UID | linux.STATX_GID); mask != 0 {
		uid, gid := ^uint32(0), ^uint32(0)
		if mask&linux.STATX_UID != 0 {
			uid = stat.UID
		}
		if mask&linux.STATX_GID != 0 {
			gid = stat.GID
		}
		record(mask, f.setOwner(uid, gid))
	}
	if clearPrivs && stat.Mask&(linux.STATX_SIZE|linux.STATX_UID|linux.STATX_GID) == 0 {
		if err := f.DropCapability(); err != nil {
			if failure == nil {
				failure = err
			}
			failed |= stat.Mask
		}
	}
	return failed, failure
}
