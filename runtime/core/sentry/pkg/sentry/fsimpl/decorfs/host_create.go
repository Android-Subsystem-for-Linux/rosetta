//go:build linux || android

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

// birth creates a host entry directly at name without staging or global
// namespace locks. Default-owner creations whose inode has no stale slot take
// zero flocks and perform zero metadata writes.
func (f *HostFile) birth(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func(string) (int, error)) (*HostFile, int, error) {
	if uint32(uid) == ^uint32(0) || uint32(gid) == ^uint32(0) {
		return nil, -1, unix.EINVAL
	}
	if f.readonly {
		return nil, -1, unix.EROFS
	}
	if !f.validName(name) || f.hidden(name) {
		return nil, -1, unix.EINVAL
	}
	dataFD := -1
	childFD := -1
	err := f.access(unix.S_IWUSR|unix.S_IXUSR, func() error {
		var createErr error
		dataFD, createErr = create(name)
		if createErr != nil {
			return createErr
		}
		var openErr error
		childFD, openErr = unix.Openat(f.FD(), name, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		if openErr != nil {
			if dataFD >= 0 {
				if fbFD, fbErr := unix.Open(f.fs.procPath(dataFD), unix.O_PATH|unix.O_CLOEXEC, 0); fbErr == nil {
					childFD = fbFD
					return nil
				}
				_ = unix.Close(dataFD)
				dataFD = -1
			}
			return openErr
		}
		return nil
	})
	if err != nil {
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
		}
		return nil, -1, err
	}
	var stat unix.Statx_t
	child, err := f.fs.newFileWithStat(childFD, f.readonly, &stat)
	if err != nil {
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
		}
		return nil, -1, err
	}
	fail := func(cause error) (*HostFile, int, error) {
		id := child.id
		var flags uint32
		if child.fileType == unix.S_IFDIR {
			flags = unix.AT_REMOVEDIR
		}
		child.Close()
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
		}
		_ = f.UnlinkIfSame(name, id.dev, id.ino, flags)
		return nil, -1, cause
	}
	wantMode := uint32(mode) & 0o7777
	if child.fileType != unix.S_IFLNK && uint32(stat.Mode)&0o7777 != wantMode {
		if err := child.chmodLocked(wantMode); err != nil {
			return fail(err)
		}
	}
	defaultUID, defaultGID := stat.Uid, stat.Gid
	if defaultUID == f.fs.hostUID {
		defaultUID = 0
	}
	if defaultGID == f.fs.hostGID {
		defaultGID = 0
	}
	if uint32(uid) == defaultUID && uint32(gid) == defaultGID {
		stale, err := child.hasSlot()
		if err != nil {
			return fail(err)
		}
		if !stale {
			return child, dataFD, nil
		}
	}
	if err := child.birthOwner(uid, gid, defaultUID, defaultGID); err != nil {
		return fail(err)
	}
	return child, dataFD, nil
}

func (f *HostFile) hasSlot() (bool, error) {
	if !f.fs.store.state.created(f.id.bucket()) {
		return false, nil
	}
	var found bool
	err := f.fs.observe(func() error {
		var err error
		found, err = f.fs.store.hasSlot(f.id)
		return err
	}, f)
	return found, err
}

func (f *HostFile) birthOwner(uid auth.KUID, gid auth.KGID, defaultUID, defaultGID uint32) error {
	unlock, err := f.fs.lockFiles(true, f)
	if err != nil {
		return err
	}
	defer unlock()
	return f.fs.store.birth(f.id, uint32(uid), uint32(gid), defaultUID, defaultGID)
}

func (f *HostFile) Create(name string, flags uint32, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (*HostFile, int, error) {
	return f.birth(name, linux.ModeRegular|mode, uid, gid, func(target string) (int, error) {
		return unix.Openat(f.FD(), target, int(flags)|unix.O_CREAT|unix.O_EXCL|unix.O_NOFOLLOW|unix.O_CLOEXEC, uint32(mode)&0o7777)
	})
}

func (f *HostFile) makeNode(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func(string) error) (*HostFile, error) {
	child, _, err := f.birth(name, mode, uid, gid, func(target string) (int, error) { return -1, create(target) })
	return child, err
}

func (f *HostFile) Mkdir(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (*HostFile, error) {
	return f.makeNode(name, linux.ModeDirectory|mode, uid, gid, func(target string) error { return unix.Mkdirat(f.FD(), target, uint32(mode)&0o7777) })
}

func (f *HostFile) Mknod(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, minor, major uint32) (*HostFile, error) {
	if mode.FileType() != linux.S_IFREG && mode.FileType() != linux.S_IFIFO && (mode.FileType() != linux.S_IFCHR || minor != 0 || major != 0) {
		return nil, unix.EPERM
	}
	return f.makeNode(name, mode, uid, gid, func(target string) error {
		return unix.Mknodat(f.FD(), target, uint32(mode), int(unix.Mkdev(major, minor)))
	})
}

func (f *HostFile) Symlink(name, target string, uid auth.KUID, gid auth.KGID) (*HostFile, error) {
	if f.fs.private(target) {
		return nil, unix.EACCES
	}
	return f.makeNode(name, linux.ModeSymlink|0o777, uid, gid, func(entry string) error { return unix.Symlinkat(target, f.FD(), entry) })
}
