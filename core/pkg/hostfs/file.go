//go:build linux || android

package hostfs

import (
	"crypto/rand"
	"encoding/hex"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/fsutil"
	"gvisor.dev/gvisor/pkg/hostcompat"
	"gvisor.dev/gvisor/pkg/sentry/fsimpl/gofer"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

// File owns an original inode reference, not the soft link used for an l2s name.
type File struct {
	fs       *Filesystem
	id       fileID
	fd       atomic.Int32
	readonly bool
	fileType uint32
	alias    bool // This reference was obtained through a managed l2s name.
}

func (fs *Filesystem) newFile(fd int, readonly bool) (*File, error) {
	var stat unix.Statx_t
	if err := hostcompat.Statx(fd, "", unix.AT_EMPTY_PATH|unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	f := &File{fs: fs, id: id, readonly: readonly, fileType: uint32(stat.Mode) & unix.S_IFMT}
	f.fd.Store(int32(fd))
	return f, nil
}

func (f *File) FD() int { return int(f.fd.Load()) }

func (f *File) Close() {
	if fd := f.fd.Swap(-1); fd >= 0 {
		_ = unix.Close(int(fd))
	}
}

func (f *File) rawStat(fd int, stat *unix.Statx_t) error {
	if err := hostcompat.Statx(fd, "", unix.AT_EMPTY_PATH|unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS|unix.STATX_BTIME, stat); err != nil {
		return err
	}
	if stat.Ino != f.id.ino || unix.Mkdev(stat.Dev_major, stat.Dev_minor) != f.id.dev {
		return unix.ESTALE
	}
	return nil
}

func (f *File) Stat(fd int, stat *unix.Statx_t) error {
	unlock, err := f.fs.lockFiles(false, f)
	if err != nil {
		return err
	}
	defer unlock()
	if err := f.rawStat(fd, stat); err != nil {
		return err
	}
	if stat.Uid == f.fs.hostUID {
		stat.Uid = 0
	}
	if stat.Gid == f.fs.hostGID {
		stat.Gid = 0
	}
	owner, err := f.fs.store.owner(f.id)
	if err != nil {
		return err
	}
	if owner.uid.Valid {
		stat.Uid = uint32(owner.uid.Int64)
	}
	if owner.gid.Valid {
		stat.Gid = uint32(owner.gid.Int64)
	}
	if stat.Nlink == 0 {
		return nil
	}
	row, linked, err := f.fs.store.findLink(f.id)
	if err != nil {
		return err
	}
	if linked {
		n := uint64(stat.Nlink) - 1 + uint64(row.count)
		if n > uint64(^uint32(0)) {
			return unix.EOVERFLOW
		}
		stat.Nlink = uint32(n)
	}
	return nil
}

func (f *File) validName(name string) bool {
	return name != "" && name != "." && name != ".." && !strings.ContainsAny(name, "/\x00")
}

func (f *File) hidden(name string) bool {
	path, err := os.Readlink(f.fs.procPath(f.FD()))
	return err == nil && f.fs.private(filepath.Join(path, name))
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

func (f *File) Lookup(name string) (gofer.HostFile, error) {
	entry := nameRef{parent: f, name: name}
	unlock, err := f.fs.lockNames(false, nil, &entry)
	if err != nil {
		return nil, err
	}
	defer unlock()
	if entry.file == nil {
		return nil, unix.ENOENT
	}
	child := entry.file
	if entry.entry == child {
		entry.entry = nil
	}
	entry.file = nil // Transfer only the original inode reference to the caller.
	return child, nil
}

// access tries the normal operation first. Only a denied operation on an
// App-owned inode with missing owner bits enters the exclusive DAC scope.
func (f *File) access(write bool, permissions uint32, operation func() error) error {
	unlock, err := f.fs.lockFiles(write, f)
	if err != nil {
		return err
	}
	err = operation()
	unlock()
	if (err != unix.EACCES && err != unix.EPERM) || f.readonly || permissions == 0 {
		return err
	}
	unlock, lockErr := f.fs.lockFiles(true, f)
	if lockErr != nil {
		return lockErr
	}
	defer unlock()
	return f.retryAccessLocked(permissions, err, operation)
}

func (f *File) tryAccessLocked(permissions uint32, operation func() error) error {
	err := operation()
	if err != unix.EACCES && err != unix.EPERM {
		return err
	}
	return f.retryAccessLocked(permissions, err, operation)
}

func (f *File) retryAccessLocked(permissions uint32, denied error, operation func() error) error {
	var before unix.Statx_t
	if err := f.rawStat(f.FD(), &before); err != nil {
		return err
	}
	added := permissions &^ uint32(before.Mode)
	if f.readonly || before.Uid != f.fs.hostUID || added == 0 || f.fileType == unix.S_IFLNK {
		return denied
	}
	if err := f.chmodLocked(uint32(before.Mode)&0o7777 | added); err != nil {
		return err
	}
	err := operation()
	var after unix.Statx_t
	if restoreErr := f.rawStat(f.FD(), &after); restoreErr != nil {
		return f.fs.failure(err, restoreErr)
	}
	// Remove only our added access bits. O_TRUNC/write may have legitimately
	// cleared set-ID bits, which must never be restored from the old snapshot.
	if restoreErr := f.chmodLocked(uint32(after.Mode) & 0o7777 &^ added); restoreErr != nil {
		return f.fs.failure(err, restoreErr)
	}
	return err
}

func (f *File) openLocked(flags uint32) (int, error) {
	if f.readonly && (flags&(unix.O_WRONLY|unix.O_RDWR|unix.O_TRUNC) != 0) {
		return -1, unix.EROFS
	}
	if f.fileType == unix.S_IFLNK {
		if flags&unix.O_PATH != 0 {
			return unix.FcntlInt(uintptr(f.FD()), unix.F_DUPFD_CLOEXEC, 0)
		}
		return -1, unix.ELOOP
	}
	if f.fileType == unix.S_IFIFO || f.fileType == unix.S_IFCHR {
		flags |= unix.O_NONBLOCK
	}
	return unix.Open(f.fs.procPath(f.FD()), int(flags|unix.O_CLOEXEC)&^unix.O_NOFOLLOW, 0)
}

func (f *File) Open(flags uint32) (int, error) {
	permissions := uint32(unix.S_IRUSR)
	if flags&unix.O_WRONLY != 0 {
		permissions = unix.S_IWUSR
	}
	if flags&unix.O_RDWR != 0 {
		permissions |= unix.S_IWUSR
	}
	if flags&unix.O_PATH != 0 {
		permissions = 0
	}
	fd := -1
	err := f.access(flags&unix.O_TRUNC != 0, permissions, func() error {
		var err error
		fd, err = f.openLocked(flags)
		return err
	})
	if fd >= 0 && flags&unix.O_TRUNC != 0 {
		err = f.fs.failure(err, f.DropCapability())
	}
	if err != nil {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		return -1, err
	}
	return fd, nil
}

func (f *File) chmodLocked(mode uint32) error {
	if f.fileType == unix.S_IFLNK {
		return unix.EOPNOTSUPP
	}
	err := unix.Fchmod(f.FD(), mode&0o7777)
	if err == unix.EBADF {
		// O_PATH is not accepted by fchmod; the magic link pins this inode.
		err = unix.Chmod(f.fs.procPath(f.FD()), mode&0o7777)
	}
	return err
}

func (f *File) Chmod(mode uint32) error {
	if f.readonly {
		return unix.EROFS
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return err
	}
	defer unlock()
	return f.chmodLocked(mode)
}

func (f *File) readlinkFD(fd int) (string, error) {
	for size := 128; size <= linux.PATH_MAX; size *= 2 {
		buf := make([]byte, size)
		n, err := unix.Readlinkat(fd, "", buf)
		if err != nil {
			return "", err
		}
		if n < len(buf) {
			return string(buf[:n]), nil
		}
	}
	return "", unix.ENAMETOOLONG
}

func (f *File) Readlink() (string, error) { return f.readlinkFD(f.FD()) }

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

func (f *File) createdFile(fd int, uid auth.KUID, gid auth.KGID) (*File, error) {
	var stat unix.Statx_t
	if err := hostcompat.Statx(fd, "", unix.AT_EMPTY_PATH|unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	if err := f.fs.store.created(id); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	child, err := f.fs.newFile(fd, f.readonly)
	if err != nil {
		return nil, err
	}
	if err := child.setOwner(uint32(uid), uint32(gid)); err != nil {
		child.Close()
		return nil, err
	}
	return child, nil
}

func (f *File) Create(name string, flags uint32, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (gofer.HostFile, int, error) {
	if f.readonly {
		return nil, -1, unix.EROFS
	}
	if !f.validName(name) || f.hidden(name) {
		return nil, -1, unix.EINVAL
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return nil, -1, err
	}
	defer unlock()
	dataFD := -1
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		var err error
		dataFD, err = unix.Openat(f.FD(), name, int(flags)|unix.O_CREAT|unix.O_EXCL|unix.O_NOFOLLOW|unix.O_CLOEXEC, uint32(mode)&0o7777)
		return err
	})
	if err != nil {
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
			cleanupErr := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
				return unix.Unlinkat(f.FD(), name, 0)
			})
			return nil, -1, f.fs.failure(err, cleanupErr)
		}
		return nil, -1, err
	}
	controlFD := -1
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		var err error
		controlFD, err = unix.Openat(f.FD(), name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		return err
	})
	if err == nil {
		err = unix.Fchmod(dataFD, uint32(mode)&0o7777)
	}
	var child *File
	if err == nil {
		child, err = f.createdFile(controlFD, uid, gid)
		controlFD = -1 // createdFile always consumes the control FD.
	}
	if err != nil {
		if controlFD >= 0 {
			_ = unix.Close(controlFD)
		}
		_ = unix.Close(dataFD)
		cleanupErr := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(f.FD(), name, 0)
		})
		return nil, -1, f.fs.failure(err, cleanupErr)
	}
	return child, dataFD, nil
}

func (f *File) makeNode(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func() error) (gofer.HostFile, error) {
	if f.readonly {
		return nil, unix.EROFS
	}
	if !f.validName(name) || f.hidden(name) {
		return nil, unix.EINVAL
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return nil, err
	}
	defer unlock()
	flags := 0
	if mode.IsDir() {
		flags = unix.AT_REMOVEDIR
	}
	cleanup := func() error {
		return f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Unlinkat(f.FD(), name, flags)
		})
	}
	created := false
	if err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		err := create()
		created = err == nil
		return err
	}); err != nil {
		if created {
			return nil, f.fs.failure(err, cleanup())
		}
		return nil, err
	}
	fd := -1
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		var err error
		fd, err = unix.Openat(f.FD(), name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		return err
	})
	if err != nil {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		return nil, f.fs.failure(err, cleanup())
	}
	child, err := f.createdFile(fd, uid, gid)
	if err == nil && mode.FileType() != linux.ModeSymlink {
		err = child.chmodLocked(uint32(mode) & 0o7777)
	}
	if err != nil {
		if child != nil {
			child.Close()
		}
		return nil, f.fs.failure(err, cleanup())
	}
	return child, nil
}

func (f *File) Mkdir(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (gofer.HostFile, error) {
	return f.makeNode(name, linux.ModeDirectory|mode, uid, gid, func() error {
		return unix.Mkdirat(f.FD(), name, uint32(mode)&0o7777)
	})
}

func (f *File) Mknod(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, minor, major uint32) (gofer.HostFile, error) {
	if mode.FileType() != linux.S_IFREG && mode.FileType() != linux.S_IFIFO && !(mode.FileType() == linux.S_IFCHR && minor == 0 && major == 0) {
		return nil, unix.EPERM
	}
	return f.makeNode(name, mode, uid, gid, func() error {
		return unix.Mknodat(f.FD(), name, uint32(mode), int(unix.Mkdev(major, minor)))
	})
}

func (f *File) Symlink(name, target string, uid auth.KUID, gid auth.KGID) (gofer.HostFile, error) {
	if f.fs.private(target) {
		return nil, unix.EACCES
	}
	return f.makeNode(name, linux.ModeSymlink|0o777, uid, gid, func() error {
		return unix.Symlinkat(target, f.FD(), name)
	})
}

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
	if clearPrivs || stat.Mask&linux.STATX_SIZE != 0 || stat.Mask&(linux.STATX_UID|linux.STATX_GID) != 0 {
		if err := f.DropCapability(); err != nil {
			if failure == nil {
				failure = err
			}
			failed |= stat.Mask
		}
	}
	return failed, failure
}

func (f *File) ReadDir() ([]gofer.HostDirent, error) {
	var names []string
	err := f.access(false, unix.S_IRUSR|unix.S_IXUSR, func() error {
		fd, err := f.openLocked(unix.O_RDONLY | unix.O_DIRECTORY)
		if err != nil {
			return err
		}
		defer func() { _ = unix.Close(fd) }()
		names = nil
		return fsutil.ForEachDirent(fd, func(_ uint64, _ int64, _ uint8, name string, _ uint16) {
			if name != "." && name != ".." && !f.hidden(name) {
				names = append(names, name)
			}
		})
	})
	if err != nil {
		return nil, err
	}
	entries := make([]gofer.HostDirent, 0, len(names))
	for _, name := range names {
		child, err := f.Lookup(name)
		if err == unix.ENOENT {
			continue // Directory enumeration is a snapshot, not a namespace lock.
		}
		if err != nil {
			return nil, err
		}
		file := child.(*File)
		entries = append(entries, gofer.HostDirent{Name: name, Dev: file.id.dev, Ino: file.id.ino, Type: uint8(file.fileType >> 12)})
		file.Close()
	}
	return entries, nil
}

func (f *File) Link(target gofer.HostFile, name string) (gofer.HostFile, error) {
	source, ok := target.(*File)
	if !ok || source.fs != f.fs {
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
func (f *File) sourceName() (*nameRef, error) {
	for {
		unlock, err := f.fs.lockFiles(false, f)
		if err != nil {
			return nil, err
		}
		_, converted, err := f.fs.store.findLink(f.id)
		var path string
		if err == nil && !converted {
			path, err = os.Readlink(f.fs.procPath(f.FD()))
		}
		unlock()
		if err != nil || converted {
			// Another link may have completed conversion after the native
			// attempt. Retry the normal counted-link branch, not the private
			// bucket directory as if it were an ordinary source parent.
			return nil, err
		}
		fd, err := unix.Open(filepath.Dir(path), unix.O_PATH|unix.O_DIRECTORY|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		if err != nil {
			if err == unix.ENOENT || err == unix.ESTALE {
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
		err = parent.access(false, unix.S_IXUSR, func() error {
			return hostcompat.Statx(parent.FD(), name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
		})
		if err == nil && f.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
			err = unix.ESTALE
		}
		if err == nil {
			return &nameRef{parent: parent, name: name}, nil
		}
		parent.Close()
		if err == unix.ENOENT || err == unix.ESTALE {
			current, readErr := os.Readlink(f.fs.procPath(f.FD()))
			if readErr == nil && current != path {
				continue // A rename/conversion changed the observed source name.
			}
		}
		return nil, err
	}
}

func (f *File) linkAttempt(source *File, name string, origin *nameRef) (gofer.HostFile, error, bool) {
	dest := nameRef{parent: f, name: name}
	names := []*nameRef{&dest}
	if origin != nil {
		names = append(names, origin)
	}
	unlock, err := f.fs.lockNames(true, []*File{source}, names...)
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
	if err != unix.EPERM && err != unix.EACCES && err != unix.EOPNOTSUPP {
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

func (f *File) linkAliasLocked(row linkCount, name string) (gofer.HostFile, error) {
	if row.count >= int64(^uint32(0))-1 {
		return nil, unix.EMLINK
	}
	created := false
	err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		err := unix.Symlinkat(f.fs.body(row), f.FD(), name)
		created = err == nil
		return err
	})
	if err != nil {
		if created {
			_, cleanupErr := f.removeAliasNameLocked(name, row)
			return nil, f.fs.failure(err, cleanupErr)
		}
		return nil, err
	}
	if err := f.fs.store.changeLink(row, row.count+1); err != nil {
		_, cleanupErr := f.removeAliasNameLocked(name, row)
		return nil, f.fs.failure(err, cleanupErr)
	}
	child, err := f.linkResultLocked(name)
	if err == nil {
		return child, nil
	}
	removed, cleanupErr := f.removeAliasNameLocked(name, row)
	if !removed {
		return nil, f.fs.failure(err, cleanupErr)
	}
	row.count++
	countErr := f.fs.store.changeLink(row, row.count-1)
	var restoreErr error
	if countErr != nil {
		restoreErr = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			return unix.Symlinkat(f.fs.body(row), f.FD(), name)
		})
	}
	return nil, f.fs.failure(err, cleanupErr, countErr, restoreErr)
}

func (f *File) linkResultLocked(name string) (gofer.HostFile, error) {
	var child *File
	err := f.tryAccessLocked(unix.S_IXUSR, func() error {
		var err error
		child, err = f.lookupLocked(name)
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
func (f *File) convertLinkLocked(source *File, origin *nameRef, name string) (gofer.HostFile, error) {
	parent, oldName := origin.parent, origin.name
	if origin.file == nil || origin.file.id != source.id || origin.file.alias {
		return nil, unix.ESTALE
	}
	var random [16]byte
	if _, err := rand.Read(random[:]); err != nil {
		return nil, err
	}
	row := linkCount{object: hex.EncodeToString(random[:]), id: source.id, count: 2}
	body := f.fs.body(row)
	var moved, sourceAlias, destAlias bool
	restoreSource := func() error {
		return parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			var stat unix.Statx_t
			if err := source.rawStatPath(body, &stat); err != nil {
				return err
			}
			err := unix.Renameat2(unix.AT_FDCWD, body, parent.FD(), oldName, unix.RENAME_NOREPLACE)
			if err == nil {
				moved = false
			}
			return err
		})
	}
	rollback := func(cause error) (gofer.HostFile, error) {
		failures := []error{cause}
		if destAlias {
			removed, err := f.removeAliasNameLocked(name, row)
			destAlias = !removed
			failures = append(failures, err)
		}
		if sourceAlias {
			removed, err := parent.removeAliasNameLocked(oldName, row)
			sourceAlias = !removed
			failures = append(failures, err)
		}
		if moved && !sourceAlias && !destAlias {
			failures = append(failures, restoreSource())
		}
		return nil, f.fs.failure(failures...)
	}
	err := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		err := unix.Renameat2(parent.FD(), oldName, unix.AT_FDCWD, body, unix.RENAME_NOREPLACE)
		moved = err == nil
		return err
	})
	if err != nil {
		return rollback(err)
	}
	if err := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		err := unix.Symlinkat(body, parent.FD(), oldName)
		sourceAlias = err == nil
		return err
	}); err != nil {
		return rollback(err)
	}
	if err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		err := unix.Symlinkat(body, f.FD(), name)
		destAlias = err == nil
		return err
	}); err != nil {
		return rollback(err)
	}
	if err := f.fs.store.insertLink(row); err != nil {
		return rollback(err)
	}
	child, err := f.linkResultLocked(name)
	if err == nil {
		return child, nil
	}
	if countErr := f.fs.store.changeLink(row, 0); countErr != nil {
		// The published names/count still agree. Report both errors instead
		// of removing names while leaving an unmodifiable positive count.
		return nil, f.fs.failure(err, countErr)
	}
	return rollback(err)
}

// rawStatPath is used only to validate a known local compensation target.
func (f *File) rawStatPath(path string, stat *unix.Statx_t) error {
	if err := hostcompat.Statx(unix.AT_FDCWD, path, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, stat); err != nil {
		return err
	}
	if f.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
		return unix.ESTALE
	}
	return nil
}

// removeNameLocked compensates a native link only if its real inode matches.
func (f *File) removeNameLocked(name string, id fileID) (bool, error) {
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

// removeAliasNameLocked compensates only a name that still refers to this
// backing object. It never removes a replacement directory entry.
func (f *File) removeAliasNameLocked(name string, row linkCount) (bool, error) {
	removed := false
	err := f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		fd, err := unix.Openat(f.FD(), name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		if err != nil {
			return err
		}
		defer func() { _ = unix.Close(fd) }()
		target, err := f.readlinkFD(fd)
		if err != nil {
			return err
		}
		if target != f.fs.body(row) {
			return unix.ESTALE
		}
		err = unix.Unlinkat(f.FD(), name, 0)
		removed = err == nil
		return err
	})
	return removed, err
}

func (f *File) removeAliasLocked(row linkCount) error {
	if row.count > 1 {
		return f.fs.store.changeLink(row, row.count-1)
	}
	// Keep the original anchor until the count update succeeds. If unlinking
	// the anchor fails, restore the row; never discard still-referenced data.
	if err := f.fs.store.changeLink(row, 0); err != nil {
		return err
	}
	var stat unix.Statx_t
	err := hostcompat.Statx(unix.AT_FDCWD, f.fs.body(row), unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat)
	if err == nil && row.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
		err = unix.ESTALE
	}
	if err == nil {
		err = unix.Unlink(f.fs.body(row))
	}
	if err != nil {
		return f.fs.failure(err, f.fs.store.insertLink(row))
	}
	return nil
}

func (f *File) Unlink(name string, flags uint32) error {
	if f.readonly {
		return unix.EROFS
	}
	if flags&^uint32(unix.AT_REMOVEDIR) != 0 {
		return unix.EINVAL
	}
	entry := nameRef{parent: f, name: name}
	unlock, err := f.fs.lockNames(true, nil, &entry)
	if err != nil {
		return err
	}
	defer unlock()
	if entry.file == nil {
		return unix.ENOENT
	}
	row, linked, err := f.fs.store.findLink(entry.file.id)
	if err != nil {
		return err
	}
	if entry.file.alias && !linked {
		return unix.EIO
	}
	removed := false
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		err := unix.Unlinkat(f.FD(), name, int(flags))
		removed = err == nil
		return err
	})
	if !removed {
		return err
	}
	if entry.file.alias {
		if countErr := f.removeAliasLocked(row); countErr != nil {
			return f.fs.failure(err, countErr, f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
				return unix.Symlinkat(f.fs.body(row), f.FD(), name)
			}))
		}
	}
	return err
}

func (f *File) Rename(oldName string, newParent gofer.HostFile, newName string, flags uint32) error {
	dest, ok := newParent.(*File)
	if !ok || f.fs != dest.fs {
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
	var row linkCount
	if target.file != nil && target.file.alias {
		var found bool
		row, found, err = f.fs.store.findLink(target.file.id)
		if err != nil {
			return err
		}
		if !found {
			return unix.EIO
		}
	}
	renamed := false
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		operation := func() error {
			err := unix.Renameat2(f.FD(), oldName, dest.FD(), newName, uint(flags))
			renamed = err == nil
			return err
		}
		if f.id == dest.id {
			return operation()
		}
		return dest.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, operation)
	})
	if !renamed || flags&unix.RENAME_EXCHANGE != 0 || target.file == nil {
		return err
	}
	if target.file.alias {
		if countErr := f.removeAliasLocked(row); countErr != nil {
			return f.fs.failure(err, countErr, f.restoreRenameLocked(&source, &target, row))
		}
	}
	return err
}

// A failed count update after replacing an alias can restore the two names.
// Refuse to overwrite an unrelated name if the host bypassed our locks.
func (f *File) restoreRenameLocked(source, target *nameRef, row linkCount) error {
	current, found, err := f.fs.store.findLink(row.id)
	if err != nil {
		return err
	}
	if !found || current.object != row.object || current.count != row.count {
		return unix.ESTALE
	}
	return f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return target.parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
			var stat unix.Statx_t
			if err := hostcompat.Statx(target.parent.FD(), target.name, unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS, &stat); err != nil {
				return err
			}
			if source.entry.id != (fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}) {
				return unix.ESTALE
			}
			if err := unix.Renameat2(target.parent.FD(), target.name, f.FD(), source.name, unix.RENAME_NOREPLACE); err != nil {
				return err
			}
			return unix.Symlinkat(f.fs.body(row), target.parent.FD(), target.name)
		})
	})
}

var _ gofer.HostFile = (*File)(nil)
