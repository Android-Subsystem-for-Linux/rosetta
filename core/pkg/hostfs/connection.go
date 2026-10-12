//go:build linux || android

package hostfs

import (
	"golang.org/x/sys/unix"
	"gvisor.dev/gvisor/pkg/abi/linux"
	"gvisor.dev/gvisor/pkg/lisafs"
	"gvisor.dev/gvisor/runsc/fsgofer"
)

// connection adapts the same HostFS source to the original LISAFS server.
// Message support, framing, dispatch and synchronization remain upstream.
type connection struct {
	fs       *Filesystem
	config   *fsgofer.Config
	readonly bool
}

func (fs *Filesystem) Connection(config *fsgofer.Config, readonly bool) lisafs.ConnectionImpl {
	return &connection{fs: fs, config: config, readonly: readonly}
}

func (c *connection) MaxMessageSize() uint32 { return lisafs.MaxMessageSize() }

func (c *connection) SupportedMessages() []lisafs.MID {
	return fsgofer.NewConnectionImpl(c.config).SupportedMessages()
}

func (c *connection) Mount(conn *lisafs.Connection, node *lisafs.Node) (*lisafs.ControlFD, lisafs.Statx, int, error) {
	fd, err := unix.Open(node.FilePath(), unix.O_PATH|unix.O_NOFOLLOW|unix.O_CLOEXEC, 0)
	if err != nil {
		return nil, lisafs.Statx{}, -1, err
	}
	file, err := c.fs.Root(fd, c.readonly)
	if err != nil {
		return nil, lisafs.Statx{}, -1, err
	}
	f := file.(*File)
	stat, err := f.lisaStat(f.FD())
	if err != nil {
		f.Close()
		return nil, lisafs.Statx{}, -1, err
	}
	donated, err := unix.FcntlInt(uintptr(f.FD()), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		f.Close()
		return nil, lisafs.Statx{}, -1, err
	}
	control := &controlFD{file: f, config: c.config}
	node.IncRef()
	control.ControlFD.Init(conn, node, linux.FileMode(stat.Mode), control)
	return control.FD(), stat, donated, nil
}

func (f *File) lisaStat(fd int) (lisafs.Statx, error) {
	var stat unix.Statx_t
	if err := f.Stat(fd, &stat); err != nil {
		return lisafs.Statx{}, err
	}
	return lisafs.Statx{
		Mask: stat.Mask, Mode: stat.Mode, DevMinor: stat.Dev_minor, DevMajor: stat.Dev_major,
		Ino: stat.Ino, Nlink: stat.Nlink, UID: stat.Uid, GID: stat.Gid,
		RdevMinor: stat.Rdev_minor, RdevMajor: stat.Rdev_major,
		Size: stat.Size, Blksize: stat.Blksize, Blocks: stat.Blocks,
		Atime: lisafs.StatxTimestamp{Sec: stat.Atime.Sec, Nsec: stat.Atime.Nsec},
		Btime: lisafs.StatxTimestamp{Sec: stat.Btime.Sec, Nsec: stat.Btime.Nsec},
		Mtime: lisafs.StatxTimestamp{Sec: stat.Mtime.Sec, Nsec: stat.Mtime.Nsec},
		Ctime: lisafs.StatxTimestamp{Sec: stat.Ctime.Sec, Nsec: stat.Ctime.Nsec},
	}, nil
}

var _ lisafs.ConnectionImpl = (*connection)(nil)
