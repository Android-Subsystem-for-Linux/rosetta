//go:build linux || android

package decorfs

import (
	"os"
	"slices"
	"strings"

	"golang.org/x/sys/unix"
)

const xattrSecurityCapability = "security.capability"

// SetStat mask bits selecting which attributes HostFile.SetStat updates.
const (
	SetStatMode  uint32 = unix.STATX_MODE
	SetStatUID   uint32 = unix.STATX_UID
	SetStatGID   uint32 = unix.STATX_GID
	SetStatSize  uint32 = unix.STATX_SIZE
	SetStatAtime uint32 = unix.STATX_ATIME
	SetStatMtime uint32 = unix.STATX_MTIME
)

// SetStatOptions describes metadata changes applied by HostFile.SetStat.
// Atime and Mtime carry unix.Timespec values, including unix.UTIME_NOW and
// unix.UTIME_OMIT sentinels.
type SetStatOptions struct {
	Mask  uint32
	Mode  uint32
	UID   uint32
	GID   uint32
	Size  uint64
	Atime unix.Timespec
	Mtime unix.Timespec
}

// clearSUIDAndSGID clears SUID and, when group-execute is set, SGID on
// non-directory modes, matching Linux privilege stripping on chown/truncate/write.
func clearSUIDAndSGID(mode uint32) uint32 {
	if mode&unix.S_IFMT == unix.S_IFDIR {
		return mode
	}
	mode &^= unix.S_ISUID
	if sgid := uint32(unix.S_ISGID | unix.S_IXGRP); mode&sgid == sgid {
		mode &^= unix.S_ISGID
	}
	return mode
}

func (*HostFile) SupportedXattr(name string) bool {
	return strings.HasPrefix(name, "user.") || strings.HasPrefix(name, "trusted.") || name == xattrSecurityCapability
}

func (f *HostFile) GetXattr(name string, size uint64) (string, error) {
	if !f.SupportedXattr(name) {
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

func (f *HostFile) AllXattrs() (map[string]string, error) {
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
	if !f.SupportedXattr(name) {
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
	slices.Sort(names)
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
	if !f.SupportedXattr(name) {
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
	return f.fs.store.remove(f.id, xattrSecurityCapability, true)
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

// SetStat applies native and virtual metadata changes and reports partial
// failures. When clearPrivs strips SUID/SGID bits, SetStat writes SetStatMode
// back into opts.Mask and stores the resulting mode in opts.Mode.
func (f *HostFile) SetStat(opts *SetStatOptions, clearPrivs bool) (uint32, error) {
	if f.readonly {
		return opts.Mask, unix.EROFS
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return opts.Mask, err
	}
	defer unlock()
	var failed uint32
	var failure error
	changed := false
	defer func() {
		if changed {
			f.BumpAttr()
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
	modeErr := f.setModeLocked(opts, clearPrivs)
	remaining := opts.Mask
	if modeErr != nil {
		record(SetStatMode, modeErr)
	} else if opts.Mask&SetStatMode != 0 {
		changed = true
		remaining &^= SetStatMode
	}
	if opts.Mask&SetStatSize != 0 {
		if err := f.dropCapabilityLocked(); err != nil {
			return failed | remaining, err
		}
	}
	if opts.Mask&SetStatSize != 0 {
		record(SetStatSize, f.tryAccessLocked(unix.S_IWUSR, func() error {
			fd, err := f.openLocked(unix.O_WRONLY)
			if err != nil {
				return err
			}
			defer func() { _ = unix.Close(fd) }()
			return unix.Ftruncate(fd, int64(opts.Size))
		}))
	}
	if mask := opts.Mask & (SetStatAtime | SetStatMtime); mask != 0 {
		record(mask, f.setTimesLocked(opts))
	}
	if mask := opts.Mask & (SetStatUID | SetStatGID); mask != 0 {
		uid, gid := ^uint32(0), ^uint32(0)
		if mask&SetStatUID != 0 {
			uid = opts.UID
		}
		if mask&SetStatGID != 0 {
			gid = opts.GID
		}
		record(mask, f.setOwner(uid, gid))
	}
	if clearPrivs && opts.Mask&(SetStatSize|SetStatUID|SetStatGID) == 0 {
		if err := f.dropCapabilityLocked(); err != nil {
			if failure == nil {
				failure = err
			}
			failed |= opts.Mask
		}
	}
	return failed, failure
}

// The inode lease protects the current mode, including changes from other
// processes. Privilege clearing must not reuse a VFS cache's permission bits.
func (f *HostFile) setModeLocked(opts *SetStatOptions, clearPrivs bool) error {
	if clearPrivs {
		mode := opts.Mode
		if opts.Mask&SetStatMode == 0 {
			var current unix.Statx_t
			if err := f.rawStat(f.FD(), &current); err != nil {
				return err
			}
			mode = uint32(current.Mode)
			opts.Mode = mode
		}
		if cleared := clearSUIDAndSGID(mode); cleared != mode || opts.Mask&SetStatMode != 0 {
			opts.Mode = cleared
			opts.Mask |= SetStatMode
		}
	}
	if opts.Mask&SetStatMode == 0 {
		return nil
	}
	if err := f.chmodLocked(opts.Mode); err != nil {
		return err
	}
	var actual unix.Statx_t
	if err := f.rawStat(f.FD(), &actual); err != nil {
		return err
	}
	opts.Mode = uint32(actual.Mode)
	return nil
}

func (f *HostFile) ClearModePrivileges() (uint32, error) {
	if f.readonly {
		return 0, unix.EROFS
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return 0, err
	}
	defer unlock()
	var opts SetStatOptions
	err = f.setModeLocked(&opts, true)
	if err == nil {
		f.BumpAttr()
	}
	return opts.Mode, err
}

func (f *HostFile) setTimesLocked(opts *SetStatOptions) error {
	times := [2]unix.Timespec{{Nsec: unix.UTIME_OMIT}, {Nsec: unix.UTIME_OMIT}}
	if opts.Mask&SetStatAtime != 0 {
		times[0] = opts.Atime
	}
	if opts.Mask&SetStatMtime != 0 {
		times[1] = opts.Mtime
	}
	path, flags := f.fs.procPath(f.FD()), 0
	if f.fileType == unix.S_IFLNK {
		var selfStat unix.Statx_t
		if err := f.rawStat(f.FD(), &selfStat); err != nil {
			return err
		}
		if selfStat.Nlink == 0 {
			return unix.ENOENT
		}
		var err error
		path, err = os.Readlink(path)
		if err != nil {
			return err
		}
		flags = unix.AT_SYMLINK_NOFOLLOW
	}
	return unix.UtimesNanoAt(unix.AT_FDCWD, path, times[:], flags)
}
