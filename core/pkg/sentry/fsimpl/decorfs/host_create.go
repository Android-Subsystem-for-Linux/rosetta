//go:build linux || android

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

// birth creates a node in three lease phases. The child's bucket is only known
// after the staged inode exists, while the parent's name must stay coordinated
// until it is published. Holding both at once would break the ascending bucket
// order, so each phase releases before the next begins and the decision record
// carries everything recovery needs in between.
func (f *hostFile) birth(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func(string) (int, error)) (*hostFile, int, error) {
	if uint32(uid) == ^uint32(0) || uint32(gid) == ^uint32(0) {
		return nil, -1, unix.EINVAL
	}
	if f.readonly {
		return nil, -1, unix.EROFS
	}
	fs := f.fs
	target := nameRef{parent: f, name: name}
	unlock, err := fs.lockNames(true, false, nil, &target)
	if err != nil {
		return nil, -1, err
	}
	release := releaseOnce(unlock)
	if target.file != nil {
		release()
		return nil, -1, unix.EEXIST
	}
	location, err := f.operationName(name, target.entry)
	if err != nil {
		release()
		return nil, -1, err
	}
	op := &operation{Kind: operationCreate, Target: location, Mode: uint32(mode)}
	if err := op.start(fs, f); err != nil {
		release()
		return nil, -1, err
	}
	staged := op.staged()
	dataFD := -1
	// fail discards the data descriptor before recovery runs: the caller only
	// takes ownership of it on success.
	fail := func(cause error) error {
		if dataFD >= 0 {
			_ = unix.Close(dataFD)
			dataFD = -1
		}
		return fs.failure(cause, op.abandon(fs, f))
	}
	err = f.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		var createErr error
		dataFD, createErr = create(staged)
		return createErr
	})
	if err != nil {
		release()
		return nil, -1, fail(err)
	}
	fs.step("staged", op)
	controlFD := -1
	err = f.tryAccessLocked(unix.S_IXUSR, func() error {
		var openErr error
		controlFD, openErr = unix.Openat(f.FD(), staged, unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
		return openErr
	})
	if err != nil {
		release()
		return nil, -1, fail(err)
	}
	child, err := fs.newFile(controlFD, f.readonly)
	if err != nil {
		// newFile already closes the descriptor on failure.
		release()
		return nil, -1, fail(err)
	}
	if child.fileType != unix.S_IFLNK {
		if err := child.chmodLocked(uint32(mode) & 0o7777); err != nil {
			child.Close()
			release()
			return nil, -1, fail(err)
		}
	}
	var actual unix.Statx_t
	if err := child.rawStat(child.FD(), &actual); err != nil {
		child.Close()
		release()
		return nil, -1, fail(err)
	}
	defaultUID, defaultGID := actual.Uid, actual.Gid
	if defaultUID == fs.hostUID {
		defaultUID = 0
	}
	if defaultGID == fs.hostGID {
		defaultGID = 0
	}
	op.Created = child.id
	if err := op.persist(fs); err != nil {
		child.Close()
		release()
		return nil, -1, fail(err)
	}
	release()

	unlockChild, err := fs.lockBucket(true, child.id.bucket())
	if err != nil {
		child.Close()
		return nil, -1, fail(err)
	}
	// A drain may have rolled this create back while no lease was held. The
	// staged inode's own link count answers that without touching the parent,
	// which may be temporarily unsearchable for a DAC window.
	var stagedStat unix.Statx_t
	if err := child.rawStat(child.FD(), &stagedStat); err != nil {
		unlockChild()
		child.Close()
		return nil, -1, fail(err)
	}
	if stagedStat.Nlink == 0 {
		unlockChild()
		child.Close()
		return nil, -1, fail(unix.ENOENT)
	}
	err = fs.store.birth(child.id, uint32(uid), uint32(gid), defaultUID, defaultGID)
	unlockChild()
	fs.step("created", op)
	if err != nil {
		child.Close()
		return nil, -1, fail(err)
	}

	unlockParent, err := fs.lockBucket(true, f.id.bucket())
	if err != nil {
		child.Close()
		return nil, -1, fail(err)
	}
	err = op.publish(fs, f)
	if err == nil {
		fs.step("published", op)
		err = op.done(fs)
	}
	unlockParent()
	if err != nil {
		child.Close()
		return nil, -1, fail(err)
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
