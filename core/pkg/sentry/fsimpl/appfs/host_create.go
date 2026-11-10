//go:build linux || android

package appfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

func (f *hostFile) birth(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func(string) (int, error)) (*hostFile, int, error) {
	if uint32(uid) == ^uint32(0) || uint32(gid) == ^uint32(0) {
		return nil, -1, unix.EINVAL
	}
	if f.readonly {
		return nil, -1, unix.EROFS
	}
	target := nameRef{parent: f, name: name}
	unlock, err := f.fs.lockNames(true, false, nil, &target)
	if err != nil {
		return nil, -1, err
	}
	defer unlock()
	if target.file != nil {
		return nil, -1, unix.EEXIST
	}
	location, err := f.operationName(name, target.entry)
	if err != nil {
		return nil, -1, err
	}
	op := &operation{Kind: operationCreate, Target: location, Mode: uint32(mode)}

	if err := op.start(f.fs, f); err != nil {
		return nil, -1, err
	}
	staged := ".appfs-" + op.ID
	dataFD := -1
	fail := func(cause error, child *hostFile) (*hostFile, int, error) {
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
		}
		recoveryErr := op.fail(f.fs, cause, f)
		if child != nil {
			child.Close()
		}
		return nil, -1, recoveryErr
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error { var err error; dataFD, err = create(staged); return err })
	if err != nil {
		return fail(err, nil)
	}
	f.fs.step("staged", op)
	controlFD := -1
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		var err error
		controlFD, err = unix.Openat(f.FD(), staged, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		return err
	})
	if err != nil {
		if controlFD >= 0 {
			_ = unix.Close(controlFD)
		}
		return fail(err, nil)
	}
	child, err := f.fs.newFile(controlFD, f.readonly)
	if err != nil {
		return fail(err, nil)
	}
	if child.fileType != unix.S_IFLNK {
		if err := child.chmodLocked(uint32(mode) & 0o7777); err != nil {
			return fail(err, child)
		}
	}
	var actual unix.Statx_t
	if err := child.rawStat(child.FD(), &actual); err != nil {
		return fail(err, child)
	}
	defaultUID, defaultGID := actual.Uid, actual.Gid
	if defaultUID == f.fs.hostUID {
		defaultUID = 0
	}
	if defaultGID == f.fs.hostGID {
		defaultGID = 0
	}
	op.Created = child.id
	if err := op.commit(f.fs, true, func(c *writeConnection) error {
		if err := f.fs.store.birth(c, child.id, uint32(uid), uint32(gid), defaultUID, defaultGID); err != nil {
			return err
		}
		return nil
	}); err != nil {
		return fail(err, child)
	}
	if err := op.recoverCreate(f.fs, f); err != nil {
		return fail(err, child)
	}
	if err := op.finish(f.fs); err != nil {
		return fail(err, child)
	}
	return child, dataFD, nil
}

func (f *hostFile) Create(name string, flags uint32, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (*hostFile, int, error) {
	return f.birth(name, linux.ModeRegular|mode, uid, gid, func(staged string) (int, error) {
		return unix.Openat(f.FD(), staged, int(flags)|unix.O_CREAT|unix.O_EXCL|unix.O_NOFOLLOW|unix.O_CLOEXEC, uint32(mode)&0o7777)
	})
}

func (f *hostFile) makeNode(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func(string) error) (*hostFile, error) {
	child, _, err := f.birth(name, mode, uid, gid, func(staged string) (int, error) { return -1, create(staged) })
	return child, err
}

func (f *hostFile) Mkdir(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID) (*hostFile, error) {
	return f.makeNode(name, linux.ModeDirectory|mode, uid, gid, func(staged string) error { return unix.Mkdirat(f.FD(), staged, uint32(mode)&0o7777) })
}

func (f *hostFile) Mknod(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, minor, major uint32) (*hostFile, error) {
	if mode.FileType() != linux.S_IFREG && mode.FileType() != linux.S_IFIFO && !(mode.FileType() == linux.S_IFCHR && minor == 0 && major == 0) {
		return nil, unix.EPERM
	}
	return f.makeNode(name, mode, uid, gid, func(staged string) error {
		return unix.Mknodat(f.FD(), staged, uint32(mode), int(unix.Mkdev(major, minor)))
	})
}

func (f *hostFile) Symlink(name, target string, uid auth.KUID, gid auth.KGID) (*hostFile, error) {
	if f.fs.private(target) {
		return nil, unix.EACCES
	}
	return f.makeNode(name, linux.ModeSymlink|0o777, uid, gid, func(staged string) error { return unix.Symlinkat(target, f.FD(), staged) })
}
