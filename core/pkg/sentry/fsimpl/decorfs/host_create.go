//go:build linux || android

package decorfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
)

// The namespace lease spans staging, owner initialization and publication.
// Recovery can acquire its exclusive lease only after all three finish or
// after the creating process exits.
func (f *hostFile) birth(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func(string) (int, error)) (*hostFile, int, error) {
	if !f.validName(name) || f.hidden(name) || f.reserved(name) {
		return nil, -1, unix.EINVAL
	}
	return f.birthEntry(name, mode, uid, gid, create)
}

// birthEntry creates the directory entry name, which differs from the guest
// name only for a layer whiteout.
func (f *hostFile) birthEntry(name string, mode linux.FileMode, uid auth.KUID, gid auth.KGID, create func(string) (int, error)) (*hostFile, int, error) {
	if uint32(uid) == ^uint32(0) || uint32(gid) == ^uint32(0) {
		return nil, -1, unix.EINVAL
	}
	if f.readonly {
		return nil, -1, unix.EROFS
	}
	lease, err := f.fs.lockSet(true, false, f)
	if err != nil {
		return nil, -1, err
	}
	defer lease.releaseNamespace()
	op := &operation{Kind: operationCreate, Mode: uint32(mode)}
	child, dataFD, err := op.stageCreate(f, name, create)
	lease.releaseBuckets()
	if err == nil {
		err = child.birthOwner(uid, gid)
	}
	if err == nil {
		f.fs.step("created", op)
		err = op.publishCreate(f)
	}
	if err == nil {
		child.layer = f.layer
		return child, dataFD, nil
	}
	if len(op.records) != 0 {
		release, cleanupErr := op.lockBuckets(f.fs)
		if cleanupErr == nil {
			cleanupErr = op.failLocked(f.fs, f)
			release()
		}
		err = f.fs.failure(err, cleanupErr)
	}
	if child != nil {
		child.Close()
	}
	if dataFD >= 0 {
		_ = unix.Close(dataFD)
	}
	return nil, -1, err
}

// stageCreate transfers the acquired descriptors to birth, including on error.
func (op *operation) stageCreate(parent *hostFile, name string, create func(string) (int, error)) (*hostFile, int, error) {
	if _, exists, err := op.nameAt(parent, name); err != nil {
		return nil, -1, err
	} else if exists {
		return nil, -1, unix.EEXIST
	}
	target, err := parent.operationName(name, nil)
	if err != nil {
		return nil, -1, err
	}
	op.Target = target
	if err := op.start(parent.fs); err != nil {
		return nil, -1, err
	}
	staged := op.staged()
	dataFD := -1
	err = parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		var createErr error
		dataFD, createErr = create(staged)
		return createErr
	})
	if err != nil {
		return nil, dataFD, err
	}
	parent.fs.step("staged", op)
	child, err := op.entry(parent, staged)
	if err != nil {
		return child, dataFD, err
	}
	if child.fileType != unix.S_IFLNK {
		if err := child.chmodLocked(op.Mode & 0o7777); err != nil {
			return child, dataFD, err
		}
	}
	op.Created = child.id
	return child, dataFD, op.persist(parent.fs)
}

func (f *hostFile) birthOwner(uid auth.KUID, gid auth.KGID) error {
	b := &f.fs.buckets[f.id.bucket()]
	if err := b.lock(true); err != nil {
		return err
	}
	defer b.unlock(true)
	var actual unix.Statx_t
	if err := f.rawStat(f.FD(), &actual); err != nil {
		return err
	}
	defaultUID, defaultGID := actual.Uid, actual.Gid
	if defaultUID == f.fs.hostUID {
		defaultUID = 0
	}
	if defaultGID == f.fs.hostGID {
		defaultGID = 0
	}
	return f.fs.store.birth(f.id, uint32(uid), uint32(gid), defaultUID, defaultGID)
}

// publishCreate renames the staged node into place. The owner slot was written before
// this point, so the name never becomes visible with an unpublished owner.
func (op *operation) publishCreate(parent *hostFile) error {
	b := &parent.fs.buckets[parent.id.bucket()]
	if err := b.lock(true); err != nil {
		return err
	}
	defer b.unlock(true)
	staged, err := op.entry(parent, op.staged())
	if err != nil {
		return err
	}
	defer staged.Close()
	if staged.id != op.Created {
		return unix.ESTALE
	}
	if err := parent.tryAccessLocked(unix.S_IWUSR|unix.S_IXUSR, func() error {
		return unix.Renameat2(parent.FD(), op.staged(), parent.FD(), op.Target.Name, unix.RENAME_NOREPLACE)
	}); err != nil {
		return err
	}
	parent.fs.step("published", op)
	return op.done(parent.fs)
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
	if f.layer && mode.FileType() == linux.S_IFCHR && minor == 0 && major == 0 {
		return f.createWhiteout(name, mode, uid, gid)
	}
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
