//go:build linux || android

package filebackend

import (
	"math"

	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/pkg/sentry/kernel/auth"
	"gvisor.dev/gvisor/runsc/fsgofer"
)

type controlFD struct {
	lisafs.ControlFD
	file   *File
	config *fsgofer.Config
}

func (c *controlFD) FD() *lisafs.ControlFD       { return &c.ControlFD }
func (c *controlFD) Close()                      { c.file.Close() }
func (c *controlFD) Stat() (lisafs.Statx, error) { return c.file.lisaStat(c.file.FD()) }

func (c *controlFD) child(file *File, name string) (*lisafs.ControlFD, lisafs.Statx, error) {
	stat, err := file.lisaStat(file.FD())
	if err != nil {
		file.Close()
		return nil, lisafs.Statx{}, err
	}
	child := &controlFD{file: file, config: c.config}
	var node *lisafs.Node
	parent := c.Node()
	parent.WithChildrenMu(func() {
		node = parent.LookupChildLocked(name)
		if node == nil {
			node = &lisafs.Node{}
			node.InitLocked(name, parent)
		} else {
			node.IncRef()
		}
	})
	child.ControlFD.Init(c.Conn(), node, linux.FileMode(stat.Mode), child)
	return child.FD(), stat, nil
}

func (c *controlFD) SetStat(req lisafs.SetStatReq) (uint32, error) {
	stat := linux.Statx{
		Mask: req.Mask, Mode: uint16(req.Mode), UID: uint32(req.UID), GID: uint32(req.GID), Size: req.Size,
		Atime: linux.StatxTimestamp{Sec: req.Atime.Sec, Nsec: uint32(req.Atime.Nsec)},
		Mtime: linux.StatxTimestamp{Sec: req.Mtime.Sec, Nsec: uint32(req.Mtime.Nsec)},
	}
	return c.file.SetStat(&stat, false)
}

func (c *controlFD) Walk(name string) (*lisafs.ControlFD, lisafs.Statx, error) {
	file, err := c.file.Lookup(name)
	if err != nil {
		return nil, lisafs.Statx{}, err
	}
	return c.child(file.(*File), name)
}

func (c *controlFD) WalkStat(path lisafs.StringArray, record func(lisafs.Statx)) error {
	file := c.file
	owned := false
	defer func() {
		if owned {
			file.Close()
		}
	}()
	for index, component := range path {
		name := string(component)
		if index != 0 || name != "" {
			next, err := file.Lookup(name)
			if err != nil {
				return err
			}
			if owned {
				file.Close()
			}
			file, owned = next.(*File), true
		}
		stat, err := file.lisaStat(file.FD())
		if err != nil {
			return err
		}
		record(stat)
		if linux.FileMode(stat.Mode).FileType() == linux.ModeSymlink {
			return nil
		}
	}
	return nil
}

func (c *controlFD) Open(flags uint32) (*lisafs.OpenFD, int, error) {
	switch c.FileType() {
	case unix.S_IFIFO:
		if !c.config.HostFifo.AllowOpen() {
			return nil, -1, unix.EPERM
		}
	case unix.S_IFSOCK:
		if !c.config.HostUDS.AllowOpen() {
			return nil, -1, unix.EPERM
		}
	case unix.S_IFCHR:
		if !c.config.CharDevicePolicy.AllowsPassthrough() {
			return nil, -1, unix.EPERM
		}
	case unix.S_IFBLK:
		return nil, -1, unix.EPERM
	}
	fd, err := c.file.Open(flags)
	if err != nil {
		return nil, -1, err
	}
	return c.open(fd, flags)
}

func (c *controlFD) open(fd int, flags uint32) (*lisafs.OpenFD, int, error) {
	donated, err := unix.FcntlInt(uintptr(fd), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		_ = unix.Close(fd)
		return nil, -1, err
	}
	open := &openFD{fd: fd, file: c.file}
	open.OpenFD.Init(c.FD(), flags, open)
	return open.FD(), donated, nil
}

func (c *controlFD) OpenCreate(mode linux.FileMode, uid lisafs.UID, gid lisafs.GID, name string, flags uint32) (*lisafs.ControlFD, lisafs.Statx, *lisafs.OpenFD, int, error) {
	file, fd, err := c.file.Create(name, flags, mode, auth.KUID(uid), auth.KGID(gid))
	if err != nil {
		return nil, lisafs.Statx{}, nil, -1, err
	}
	child, stat, err := c.child(file.(*File), name)
	if err != nil {
		_ = unix.Close(fd)
		return nil, lisafs.Statx{}, nil, -1, err
	}
	donated, err := unix.FcntlInt(uintptr(fd), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		_ = unix.Close(fd)
		child.RemoveFromConn()
		return nil, lisafs.Statx{}, nil, -1, err
	}
	open := &openFD{fd: fd, file: file.(*File)}
	open.OpenFD.Init(child, flags, open)
	return child, stat, open.FD(), donated, nil
}

func (c *controlFD) Mkdir(mode linux.FileMode, uid lisafs.UID, gid lisafs.GID, name string) (*lisafs.ControlFD, lisafs.Statx, error) {
	file, err := c.file.Mkdir(name, mode, auth.KUID(uid), auth.KGID(gid))
	if err != nil {
		return nil, lisafs.Statx{}, err
	}
	return c.child(file.(*File), name)
}

func (c *controlFD) Mknod(mode linux.FileMode, uid lisafs.UID, gid lisafs.GID, name string, minor, major uint32) (*lisafs.ControlFD, lisafs.Statx, error) {
	if mode.FileType() != linux.S_IFREG && mode.FileType() != linux.S_IFIFO && !(mode.FileType() == linux.S_IFCHR && minor == 0 && major == 0) {
		return nil, lisafs.Statx{}, unix.EPERM
	}
	file, err := c.file.Mknod(name, mode, auth.KUID(uid), auth.KGID(gid), minor, major)
	if err != nil {
		return nil, lisafs.Statx{}, err
	}
	return c.child(file.(*File), name)
}

func (c *controlFD) Symlink(name, target string, uid lisafs.UID, gid lisafs.GID) (*lisafs.ControlFD, lisafs.Statx, error) {
	file, err := c.file.Symlink(name, target, auth.KUID(uid), auth.KGID(gid))
	if err != nil {
		return nil, lisafs.Statx{}, err
	}
	return c.child(file.(*File), name)
}

func (c *controlFD) Link(dir lisafs.ControlFDImpl, name string) (*lisafs.ControlFD, lisafs.Statx, error) {
	parent, ok := dir.(*controlFD)
	if !ok {
		return nil, lisafs.Statx{}, unix.EXDEV
	}
	file, err := parent.file.Link(c.file, name)
	if err != nil {
		return nil, lisafs.Statx{}, err
	}
	return parent.child(file.(*File), name)
}

func (c *controlFD) StatFS() (lisafs.StatFS, error) {
	var stat unix.Statfs_t
	if err := unix.Fstatfs(c.file.FD(), &stat); err != nil {
		return lisafs.StatFS{}, err
	}
	return lisafs.StatFS{Type: uint64(stat.Type), BlockSize: stat.Bsize, Blocks: stat.Blocks,
		BlocksFree: stat.Bfree, BlocksAvailable: stat.Bavail, Files: stat.Files,
		FilesFree: stat.Ffree, NameLength: uint64(stat.Namelen)}, nil
}

func (c *controlFD) Readlink(buffer func(uint32) []byte) (uint16, error) {
	value, err := c.file.Readlink()
	if err != nil {
		return 0, err
	}
	if len(value) > math.MaxUint16 {
		return 0, unix.ENAMETOOLONG
	}
	copy(buffer(uint32(len(value))), value)
	return uint16(len(value)), nil
}

func (c *controlFD) Unlink(name string, flags uint32) error { return c.file.Unlink(name, flags) }

func (c *controlFD) RenameAt(name string, newDir lisafs.ControlFDImpl, newName string) error {
	return c.RenameAt2(name, newDir, newName, 0)
}

func (c *controlFD) RenameAt2(name string, newDir lisafs.ControlFDImpl, newName string, flags uint32) error {
	dir, ok := newDir.(*controlFD)
	if !ok {
		return unix.EXDEV
	}
	return c.file.Rename(name, dir.file, newName, flags)
}

func (c *controlFD) Renamed() {} // File owns an inode FD, not a pathname.

func (c *controlFD) GetXattr(name string, size uint32, buffer func(uint32) []byte) (uint16, error) {
	value, err := c.file.GetXattr(name, uint64(size))
	if err != nil {
		return 0, err
	}
	if len(value) > math.MaxUint16 {
		return 0, unix.EOVERFLOW // Original LISAFS field; local directfs supports 64KiB.
	}
	copy(buffer(uint32(len(value))), value)
	return uint16(len(value)), nil
}

func (c *controlFD) SetXattr(name, value string, flags uint32) error {
	return c.file.SetXattr(name, value, flags)
}

func (c *controlFD) ListXattr(size uint64) (lisafs.StringArray, error) {
	names, err := c.file.ListXattr(size)
	result := make(lisafs.StringArray, len(names))
	copy(result, names)
	return result, err
}

func (c *controlFD) RemoveXattr(name string) error { return c.file.RemoveXattr(name) }

var _ lisafs.ControlFDImpl = (*controlFD)(nil)
