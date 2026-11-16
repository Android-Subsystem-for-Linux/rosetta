//go:build linux || android

package decorfs

import (
	"os"
	"path/filepath"
	"sync/atomic"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/hostcompat"
)

// hostFile owns the descriptor that pins a host inode. Data and mmap handles
// opened through it have independent lifetimes.
type hostFile struct {
	fs       *hostState
	id       fileID
	fd       atomic.Int32
	readonly bool
	fileType uint32
	alias    bool // This reference was obtained through a managed l2s name.
	// for this inode's bucket.
}

func (fs *hostState) newFile(fd int, readonly bool) (*hostFile, error) {
	return fs.newFileWithStat(fd, readonly, nil)
}

func (fs *hostState) newFileWithStat(fd int, readonly bool, stat *unix.Statx_t) (*hostFile, error) {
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
	f := &hostFile{fs: fs, id: id, readonly: readonly, fileType: uint32(stat.Mode) & unix.S_IFMT}
	f.fd.Store(int32(fd))
	return f, nil
}

func (f *hostFile) FD() int { return int(f.fd.Load()) }

func (f *hostFile) Close() {
	if fd := f.fd.Swap(-1); fd >= 0 {
		_ = unix.Close(int(fd))
	}
}

func (f *hostFile) locator() string {
	path, err := os.Readlink(f.fs.procPath(f.FD()))
	if err != nil || !filepath.IsAbs(path) {
		return ""
	}
	var stat unix.Statx_t
	// The kernel's FD path remains a locator when searching an ancestor is
	// denied. Held-directory operations do not require that search; recovery
	// verifies the recorded inode when opening the locator or using its FD.
	if err := f.rawStatPath(path, &stat); err != nil {
		if err != unix.EACCES && err != unix.EPERM {
			return ""
		}
		// A live name may itself end in " (deleted)". If an ancestor blocks
		// path verification, reject an unlinked inode by its held FD instead
		// of treating the kernel's textual suffix as proof of deletion.
		if err := f.rawStat(f.FD(), &stat); err != nil || stat.Nlink == 0 {
			return ""
		}
	}
	return filepath.Clean(path)
}

func (f *hostFile) operationName(name string, entry *hostFile) (operationName, error) {
	result := operationName{Path: f.locator(), Parent: f.id, Name: name}
	if entry != nil {
		result.Entry = entry.id
	}
	if !result.valid() {
		return operationName{}, unix.ENOENT
	}
	return result, nil
}

func (f *hostFile) rawStat(fd int, stat *unix.Statx_t) error {
	if err := hostcompat.Statx(fd, "", unix.AT_EMPTY_PATH|unix.AT_SYMLINK_NOFOLLOW, unix.STATX_BASIC_STATS|unix.STATX_BTIME, stat); err != nil {
		return err
	}
	if stat.Ino != f.id.ino || unix.Mkdev(stat.Dev_major, stat.Dev_minor) != f.id.dev {
		return unix.ESTALE
	}
	return nil
}

func (f *hostFile) Stat(fd int, stat *unix.Statx_t) error {
	unlock, err := f.fs.lockFiles(false, f)
	if err != nil {
		return err
	}
	defer unlock()
	if err := f.rawStat(fd, stat); err != nil {
		return err
	}
	return f.applyStatAttributes(stat)
}

// applyStatAttributes requires the inode's bucket lease and a host stat for
// that same pinned inode, so temporary modes and unrelated owners cannot leak.
func (f *hostFile) applyStatAttributes(stat *unix.Statx_t) error {
	if stat.Uid == f.fs.hostUID {
		stat.Uid = 0
	}
	if stat.Gid == f.fs.hostGID {
		stat.Gid = 0
	}
	owner, row, linked, err := f.fs.store.attributes(f.id)
	if err != nil {
		return err
	}
	if owner.hasUID {
		stat.Uid = owner.uid
	}
	if owner.hasGID {
		stat.Gid = owner.gid
	}
	if stat.Nlink == 0 {
		return nil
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

func (f *hostFile) access(write bool, permissions uint32, operation func() error) error {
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

func (f *hostFile) tryAccessLocked(permissions uint32, operation func() error) error {
	err := operation()
	if err != unix.EACCES && err != unix.EPERM {
		return err
	}
	return f.retryAccessLocked(permissions, err, operation)
}

func (f *hostFile) retryAccessLocked(permissions uint32, denied error, action func() error) error {
	var before unix.Statx_t
	if err := f.rawStat(f.FD(), &before); err != nil {
		return err
	}
	added := permissions &^ uint32(before.Mode)
	if f.readonly || before.Uid != f.fs.hostUID || added == 0 || f.fileType == unix.S_IFLNK {
		return denied
	}
	op := &operation{Kind: operationDAC, Original: f.id, Added: added, Path: f.locator()}
	if err := op.start(f.fs, f); err != nil {
		return err
	}
	if err := f.chmodLocked(uint32(before.Mode)&0o7777 | added); err != nil {
		return f.fs.failure(err, op.done(f.fs))
	}
	f.fs.step("mode-added", op)
	err := action()
	var after unix.Statx_t
	if restoreErr := f.rawStat(f.FD(), &after); restoreErr != nil {
		return f.fs.failure(err, restoreErr)
	}
	// Never re-add set-ID bits legitimately removed by a native mutation.
	if restoreErr := f.chmodLocked(uint32(after.Mode) & 0o7777 &^ added); restoreErr != nil {
		return f.fs.failure(err, restoreErr)
	}
	f.fs.step("mode-restored", op)
	if finishErr := op.done(f.fs); finishErr != nil {
		return f.fs.failure(err, finishErr)
	}
	return err
}

func (f *hostFile) openLocked(flags uint32) (int, error) {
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

func (f *hostFile) Open(flags uint32) (int, error) {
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
	err := f.access(flags&unix.O_TRUNC != 0, permissions, func() error {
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
	return fd, nil
}

func (f *hostFile) chmodLocked(mode uint32) error {
	if f.fileType == unix.S_IFLNK {
		return unix.EOPNOTSUPP
	}
	// The proc magic link addresses the pinned inode even for O_PATH and
	// deleted files, without first issuing an fchmod that O_PATH rejects.
	return unix.Chmod(f.fs.procPath(f.FD()), mode&0o7777)
}

func (f *hostFile) Chmod(mode uint32) error {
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

func (f *hostFile) readlinkFD(fd int) (string, error) {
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

func (f *hostFile) Readlink() (string, error) { return f.readlinkFD(f.FD()) }

func (f *hostFile) Sync(fd int, dataOnly bool) error {
	flags := uint32(unix.O_RDONLY)
	if f.fileType == unix.S_IFDIR {
		flags |= unix.O_DIRECTORY
	}
	actual := fd
	opened := -1
	defer func() {
		if opened >= 0 {
			_ = unix.Close(opened)
		}
	}()
	if err := f.access(false, unix.S_IRUSR, func() error {
		if actual < 0 || actual == f.FD() {
			var err error
			opened, err = f.openLocked(flags)
			if err != nil {
				return err
			}
			actual = opened
		}
		var stat unix.Statx_t
		return f.rawStat(actual, &stat)
	}); err != nil {
		return err
	}
	// Temporary access has been restored before persisting the real inode.
	if dataOnly {
		return unix.Fdatasync(actual)
	}
	if err := unix.Fsync(actual); err != nil {
		return err
	}
	// The table is mapped state, not a file descriptor: keep the write out of a
	// concurrent rewrite by holding the bucket lease across the sync.
	unlock, err := f.fs.lockBucket(false, f.id.bucket())
	if err != nil {
		return err
	}
	defer unlock()
	return f.fs.store.sync(f.id)
}

func (f *hostFile) StatFS() (linux.Statfs, error) {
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
