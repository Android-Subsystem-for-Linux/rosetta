//go:build linux || android

package decorfs

import (
	"errors"
	"os"
	"path/filepath"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/hostcompat"
)

// HostFile owns the descriptor that pins a host inode. Its methods present the
// guest view decorfs keeps for the inode and its entries: owners, xattrs and
// l2s hardlinks. Data and mmap handles opened through it have independent
// lifetimes.
type HostFile struct {
	fs       *Host
	id       fileID
	fd       atomic.Int32
	readonly bool
	fileType uint32
	alias    bool // This reference was obtained through a managed l2s name.
}

func (fs *Host) newFile(fd int, readonly bool) (*HostFile, error) {
	return fs.newFileWithStat(fd, readonly, nil)
}

func (fs *Host) newFileWithStat(fd int, readonly bool, stat *unix.Statx_t) (*HostFile, error) {
	mask := unix.STATX_BASIC_STATS
	if stat == nil {
		stat = &unix.Statx_t{}
	} else {
		mask |= unix.STATX_BTIME
	}
	if err := hostcompat.Statx(fd, "", unix.AT_EMPTY_PATH|unix.AT_SYMLINK_NOFOLLOW, mask, stat); err != nil {
		_ = unix.Close(fd)
		return nil, err
	}
	id := fileID{unix.Mkdev(stat.Dev_major, stat.Dev_minor), stat.Ino}
	f := &HostFile{fs: fs, id: id, readonly: readonly, fileType: uint32(stat.Mode) & unix.S_IFMT}
	f.fd.Store(int32(fd))
	return f, nil
}

func (f *HostFile) FD() int { return int(f.fd.Load()) }

func (f *HostFile) Close() {
	if fd := f.fd.Swap(-1); fd >= 0 {
		_ = unix.Close(int(fd))
	}
}

func (f *HostFile) attrEpoch() uint32 {
	return f.fs.store.state.attrEpoch(f.id.bucket())
}

func (f *HostFile) bumpAttr() {
	f.fs.store.state.bumpAttr(f.id.bucket())
}

func (f *HostFile) locator() string {
	path, err := os.Readlink(f.fs.procPath(f.FD()))
	if err != nil || !filepath.IsAbs(path) {
		return ""
	}
	var stat unix.Statx_t
	if err := f.rawStatPath(path, &stat); err != nil {
		if !errors.Is(err, unix.EACCES) && !errors.Is(err, unix.EPERM) {
			return ""
		}
		if err := f.rawStat(f.FD(), &stat); err != nil || stat.Nlink == 0 {
			return ""
		}
	}
	return filepath.Clean(path)
}

func (f *HostFile) rawStat(fd int, stat *unix.Statx_t) error {
	if err := hostcompat.Statx(fd, "", unix.AT_EMPTY_PATH|unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS|unix.STATX_BTIME, stat); err != nil {
		return err
	}
	if stat.Ino != f.id.ino || unix.Mkdev(stat.Dev_major, stat.Dev_minor) != f.id.dev {
		return unix.ESTALE
	}
	return nil
}

func (f *HostFile) Stat(fd int, stat *unix.Statx_t) error {
	_, _, err := f.statWithHint(fd, stat)
	return err
}

// statWithHint returns host+virtual metadata along with whether the inode has
// any xattrs stored and the bucket's attrEpoch observed during the stat.
func (f *HostFile) statWithHint(fd int, stat *unix.Statx_t) (bool, uint32, error) {
	var hasXattrs bool
	var epoch uint32
	err := f.fs.observe(func() error {
		epoch = f.attrEpoch()
		if err := f.rawStat(fd, stat); err != nil {
			return err
		}
		var err error
		hasXattrs, err = f.applyStatAttributes(stat)
		return err
	}, f)
	return hasXattrs, epoch, err
}

// applyStatAttributes runs in an observation or lease of the inode's bucket
// together with a host stat of that same pinned inode, so temporary modes and
// unrelated owners cannot leak.
func (f *HostFile) applyStatAttributes(stat *unix.Statx_t) (bool, error) {
	if stat.Uid == f.fs.hostUID {
		stat.Uid = 0
	}
	if stat.Gid == f.fs.hostGID {
		stat.Gid = 0
	}
	owner, row, linked, hasXattrs, err := f.fs.store.attributes(f.id)
	if err != nil {
		return false, err
	}
	if owner.hasUID {
		stat.Uid = owner.uid
	}
	if owner.hasGID {
		stat.Gid = owner.gid
	}
	if stat.Nlink == 0 {
		return hasXattrs, nil
	}
	if linked {
		n := uint64(stat.Nlink) - 1 + uint64(row.count)
		if n > uint64(^uint32(0)) {
			return false, unix.EOVERFLOW
		}
		stat.Nlink = uint32(n)
	}
	return hasXattrs, nil
}

// access runs a host operation that reads no decorfs state. If the host
// denies it, the operation runs again with the missing owner permissions
// added under the inode's exclusive lease.
func (f *HostFile) access(permissions uint32, operation func() error) error {
	return f.widen(permissions, operation, operation())
}

// accessTwo runs a host operation involving two directories without locking in
// the common case, widening both under sorted bucket locks only on EACCES/EPERM.
func (f *HostFile) accessTwo(other *HostFile, permissions uint32, operation func() error) error {
	err := operation()
	if (!errors.Is(err, unix.EACCES) && !errors.Is(err, unix.EPERM)) || permissions == 0 {
		return err
	}
	if f == other {
		return f.widen(permissions, operation, err)
	}
	if f.readonly && other.readonly {
		return err
	}
	unlock, lockErr := f.fs.lockFiles(true, f, other)
	if lockErr != nil {
		return lockErr
	}
	defer unlock()
	return f.tryAccessLocked(permissions, func() error {
		return other.tryAccessLocked(permissions, operation)
	})
}

// observeAccess is access for an observation of decorfs state; see observe.
func (f *HostFile) observeAccess(permissions uint32, observation func() error) error {
	return f.widen(permissions, observation, f.fs.observe(observation, f))
}

func (f *HostFile) widen(permissions uint32, operation func() error, err error) error {
	if (!errors.Is(err, unix.EACCES) && !errors.Is(err, unix.EPERM)) || f.readonly || permissions == 0 {
		return err
	}
	unlock, lockErr := f.fs.lockFiles(true, f)
	if lockErr != nil {
		return lockErr
	}
	defer unlock()
	return f.retryAccessLocked(permissions, err, operation)
}

func (f *HostFile) tryAccessLocked(permissions uint32, operation func() error) error {
	err := operation()
	if !errors.Is(err, unix.EACCES) && !errors.Is(err, unix.EPERM) {
		return err
	}
	return f.retryAccessLocked(permissions, err, operation)
}

func (f *HostFile) retryAccessLocked(permissions uint32, denied error, action func() error) error {
	var before unix.Statx_t
	if err := f.rawStat(f.FD(), &before); err != nil {
		return err
	}
	added := permissions &^ uint32(before.Mode)
	if f.readonly || before.Uid != f.fs.hostUID || added == 0 || f.fileType == unix.S_IFLNK {
		return denied
	}
	bucket := f.id.bucket()
	if err := f.fs.writeDAC(bucket, f.id, added, f.locator()); err != nil {
		return err
	}
	if err := f.chmodLocked(uint32(before.Mode)&0o7777 | added); err != nil {
		return f.fs.failure(err, f.fs.clearDAC(bucket))
	}
	f.fs.dacHook("mode-added", f.id)
	err := action()
	var after unix.Statx_t
	if restoreErr := f.rawStat(f.FD(), &after); restoreErr != nil {
		return f.fs.failure(err, restoreErr)
	}
	// Never re-add set-ID bits legitimately removed by a native mutation.
	if restoreErr := f.chmodLocked(uint32(after.Mode) & 0o7777 &^ added); restoreErr != nil {
		return f.fs.failure(err, restoreErr)
	}
	f.fs.dacHook("mode-restored", f.id)
	if clearErr := f.fs.clearDAC(bucket); clearErr != nil {
		return f.fs.failure(err, clearErr)
	}
	return err
}

func (f *HostFile) openLocked(flags uint32) (int, error) {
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

func (f *HostFile) Open(flags uint32) (int, error) {
	if f.readonly && flags&(unix.O_WRONLY|unix.O_RDWR|unix.O_TRUNC) != 0 {
		return -1, unix.EROFS
	}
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
	if flags&unix.O_TRUNC != 0 {
		if err := f.DropCapability(); err != nil {
			return -1, err
		}
	}
	fd := -1
	err := f.access(permissions, func() error {
		var err error
		fd, err = f.openLocked(flags)
		return err
	})
	if err != nil {
		if fd >= 0 {
			_ = unix.Close(fd)
		}
		return -1, err
	}
	if flags&unix.O_TRUNC != 0 {
		f.bumpAttr()
	}
	return fd, nil
}

func (f *HostFile) chmodLocked(mode uint32) error {
	if f.fileType == unix.S_IFLNK {
		return unix.EOPNOTSUPP
	}
	// The proc magic link addresses the pinned inode even for O_PATH and
	// deleted files, without first issuing an fchmod that O_PATH rejects.
	return unix.Chmod(f.fs.procPath(f.FD()), mode&0o7777)
}

func (f *HostFile) Chmod(mode uint32) error {
	if f.readonly {
		return unix.EROFS
	}
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return err
	}
	defer unlock()
	if err := f.chmodLocked(mode); err != nil {
		return err
	}
	f.bumpAttr()
	return nil
}

func readlinkAt(dirFD int, name string) (string, error) {
	var small [256]byte
	n, err := unix.Readlinkat(dirFD, name, small[:])
	if err != nil {
		return "", err
	}
	if n < len(small) {
		return string(small[:n]), nil
	}
	for size := 512; size <= linux.PATH_MAX; size *= 2 {
		buf := make([]byte, size)
		n, err := unix.Readlinkat(dirFD, name, buf)
		if err != nil {
			return "", err
		}
		if n < len(buf) {
			return string(buf[:n]), nil
		}
	}
	return "", unix.ENAMETOOLONG
}

func (*HostFile) readlinkFD(fd int) (string, error) {
	return readlinkAt(fd, "")
}

func (f *HostFile) Readlink() (string, error) { return f.readlinkFD(f.FD()) }

func (f *HostFile) StatFS() (linux.Statfs, error) {
	var statFS unix.Statfs_t
	if err := unix.Fstatfs(f.FD(), &statFS); err != nil {
		return linux.Statfs{}, err
	}
	return linux.Statfs{
		Type:            linux.V9FS_MAGIC,
		BlockSize:       statFS.Bsize,
		FragmentSize:    statFS.Frsize,
		Blocks:          statFS.Blocks,
		BlocksFree:      statFS.Bfree,
		BlocksAvailable: statFS.Bavail,
		Files:           statFS.Files,
		FilesFree:       statFS.Ffree,
		NameLength:      uint64(statFS.Namelen),
	}, nil
}
