//go:build linux || android

package decorfs

import (
	"os"
	"sort"
	"strings"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fsutil"
	"gvisor.dev/gvisor/pkg/sentry/vfs"
)

func (*HostFile) supportedXattr(name string) bool {
	return strings.HasPrefix(name, "user.") || strings.HasPrefix(name, "trusted.") || name == linux.XATTR_SECURITY_CAPABILITY
}

func (f *HostFile) GetXattr(name string, size uint64) (string, error) {
	if !f.supportedXattr(name) {
		return "", unix.EOPNOTSUPP
	}
	var value string
	err := f.fs.observe(func() error {
		var err error
		value, err = f.fs.store.get(f.id, name, size)
		return err
	}, f)
	return value, err
}

func (f *HostFile) allXattrs() (map[string]string, error) {
	if !f.fs.store.state.created(f.id.bucket()) {
		return nil, nil
	}
	var attrs map[string]string
	err := f.fs.observe(func() error {
		var err error
		attrs, err = f.fs.store.allXattrs(f.id)
		return err
	}, f)
	return attrs, err
}

func (f *HostFile) manageable() error {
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

func (f *HostFile) SetXattr(name, value string, flags uint32) error {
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

func (f *HostFile) ListXattr(size uint64) ([]string, error) {
	var names []string
	if err := f.fs.observe(func() error {
		var err error
		names, err = f.fs.store.list(f.id)
		return err
	}, f); err != nil {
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

func (f *HostFile) RemoveXattr(name string) error {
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

// DropCapability clears the capability xattr before a data write. When no
// inode in the host or bucket carries security.capability (the 99.99% case),
// a single atomic load returns immediately without locking or observing.
func (f *HostFile) DropCapability() error {
	state := f.fs.store.state
	if state.capTotal() == 0 || state.bucketCap(f.id.bucket()) == 0 {
		return nil
	}
	var present bool
	if err := f.fs.observe(func() error {
		var err error
		present, err = f.fs.store.hasCap(f.id)
		return err
	}, f); err != nil || !present {
		return err
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return err
	}
	defer unlock()
	return f.dropCapabilityLocked()
}

// dropCapabilityLocked requires the inode bucket lease.
func (f *HostFile) dropCapabilityLocked() error {
	state := f.fs.store.state
	if state.capTotal() == 0 || state.bucketCap(f.id.bucket()) == 0 {
		return nil
	}
	return f.fs.store.remove(f.id, linux.XATTR_SECURITY_CAPABILITY, true)
}

func (f *HostFile) setOwner(uid, gid uint32) error {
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
func (f *HostFile) SetStat(stat *linux.Statx, clearPrivs bool) (uint32, error) {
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
	changed := false
	defer func() {
		if changed {
			f.bumpAttr()
		}
	}()
	record := func(mask uint32, err error) {
		if err != nil {
			failed |= mask
			failure = err
		} else if mask != 0 {
			changed = true
		}
	}
	modeErr := f.setModeLocked(stat, clearPrivs)
	remaining := stat.Mask
	if modeErr != nil {
		record(linux.STATX_MODE, modeErr)
	} else if stat.Mask&linux.STATX_MODE != 0 {
		changed = true
		remaining &^= linux.STATX_MODE
	}
	if stat.Mask&linux.STATX_SIZE != 0 {
		if err := f.dropCapabilityLocked(); err != nil {
			return failed | remaining, err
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
		record(mask, f.setTimesLocked(stat))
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
		if err := f.dropCapabilityLocked(); err != nil {
			if failure == nil {
				failure = err
			}
			failed |= stat.Mask
		}
	}
	return failed, failure
}

// The inode lease protects the current mode, including changes from other
// Kernels. Privilege clearing must not reuse a VFS cache's permission bits.
func (f *HostFile) setModeLocked(stat *linux.Statx, clearPrivs bool) error {
	if clearPrivs {
		mode := uint32(stat.Mode)
		if stat.Mask&linux.STATX_MODE == 0 {
			var current unix.Statx_t
			if err := f.rawStat(f.FD(), &current); err != nil {
				return err
			}
			mode = uint32(current.Mode)
			stat.Mode = current.Mode
		}
		if cleared := vfs.ClearSUIDAndSGID(mode); cleared != mode || stat.Mask&linux.STATX_MODE != 0 {
			stat.Mode = uint16(cleared)
			stat.Mask |= linux.STATX_MODE
		}
	}
	if stat.Mask&linux.STATX_MODE == 0 {
		return nil
	}
	if err := f.chmodLocked(uint32(stat.Mode)); err != nil {
		return err
	}
	var actual unix.Statx_t
	if err := f.rawStat(f.FD(), &actual); err != nil {
		return err
	}
	stat.Mode = actual.Mode
	return nil
}

func (f *HostFile) clearModePrivileges() (uint32, error) {
	if f.readonly {
		return 0, unix.EROFS
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return 0, err
	}
	defer unlock()
	var stat linux.Statx
	err = f.setModeLocked(&stat, true)
	if err == nil {
		f.bumpAttr()
	}
	return uint32(stat.Mode), err
}

func (f *HostFile) setTimesLocked(stat *linux.Statx) error {
	times := [2]unix.Timespec{{Nsec: unix.UTIME_OMIT}, {Nsec: unix.UTIME_OMIT}}
	if stat.Mask&linux.STATX_ATIME != 0 {
		times[0] = unix.Timespec{Sec: stat.Atime.Sec, Nsec: int64(stat.Atime.Nsec)}
	}
	if stat.Mask&linux.STATX_MTIME != 0 {
		times[1] = unix.Timespec{Sec: stat.Mtime.Sec, Nsec: int64(stat.Mtime.Nsec)}
	}
	path, flags := f.fs.procPath(f.FD()), 0
	if f.fileType == unix.S_IFLNK {
		var err error
		path, err = os.Readlink(path)
		if err != nil {
			return err
		}
		flags = unix.AT_SYMLINK_NOFOLLOW
	}
	return fsutil.Utimensat(unix.AT_FDCWD, path, times, flags)
}
